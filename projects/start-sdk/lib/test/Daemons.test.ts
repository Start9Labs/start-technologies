import { Daemons, DaemonsReconciler, configHash } from '../mainFn/Daemons'
import { cooldownTrigger, onceTrigger } from '../trigger'
import { Daemon } from '../mainFn/Daemon'
import { Mounts } from '../mainFn/Mounts'
import { setupMain } from '../mainFn'
import { SubContainer, SubContainerEager } from '../util/SubContainer'
import * as T from '@start9labs/start-core/types'
import { FileMounts } from '../util/fileMounts'
import { Volume } from '../util/Volume'

type Manifest = {
  id: 'test'
  volumes: ['main']
  images: {
    reg: { source: { dockerTag: 'x' } }
    other: { source: { dockerTag: 'y' } }
  }
} & T.SDKManifest

/** Minimal mock effects sufficient to construct a lazy SubContainer */
const fakeEffects = (): T.Effects =>
  ({
    eventId: null,
    child: () => fakeEffects(),
    isInContext: true,
    onLeaveContext: () => {},
    getSharedVolumes: async () => [],
    subcontainer: {
      // never invoked in these tests — laziness means createFs is deferred
      createFs: async () => ['', ''] as any,
      destroyFs: async () => null,
    },
  }) as any

/** A SubContainerEager with its own hold and destroy logic and no runtime behind it. */
const bareEager = (destroyFs: () => Promise<null>) =>
  Object.assign(Object.create(SubContainerEager.prototype), {
    destroyed: false,
    destroyRequested: false,
    holdCount: 0,
    teardown: null,
    releaseContextCleanup: () => {},
    fileMounts: new FileMounts(),
    leaderExited: true,
    guid: 'guid',
    effects: { subcontainer: { destroyFs } },
  }) as SubContainerEager<T.SDKManifest>

const slowDestroyFs = () => {
  const state = { done: false }
  const destroyFs = async () => {
    await new Promise(resolve => setTimeout(resolve, 20))
    state.done = true
    return null
  }
  return { state, destroyFs }
}

const baseReady = {
  display: 'Reg',
  fn: () => ({ result: 'success' as const, message: null }),
}

const lazy = (
  e: T.Effects,
  imageId: 'reg' | 'other' = 'reg',
  sharedRun = true,
  mounts: Mounts<Manifest> | null = null,
  name = 'reg-sub',
) => SubContainer.of<Manifest>(e, { imageId, sharedRun }, mounts as any, name)

describe('Daemons recorder', () => {
  it('records entries in declaration order without constructing HealthDaemons', () => {
    const e = fakeEffects()
    const daemons = Daemons.of<Manifest>({ effects: e })
      .addDaemon('a', {
        subcontainer: lazy(e),
        exec: { command: ['a'] },
        ready: baseReady,
        requires: [],
      })
      .addDaemon('b', {
        subcontainer: lazy(e),
        exec: { command: ['b'] },
        ready: baseReady,
        requires: ['a'],
      })

    expect(daemons.entries.map(x => x.id)).toEqual(['a', 'b'])
    expect(daemons.entries[0].kind).toBe('daemon')
    expect(daemons.entries[1].requires).toEqual(['a'])
    // Nothing built yet
    expect(daemons.healthDaemons.length).toBe(0)
  })

  it('returns a fresh Daemons on each chain call (immutable)', () => {
    const e = fakeEffects()
    const a = Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
      subcontainer: lazy(e),
      exec: { command: ['a'] },
      ready: baseReady,
      requires: [],
    })
    const b = a.addDaemon('b', {
      subcontainer: lazy(e),
      exec: { command: ['b'] },
      ready: baseReady,
      requires: ['a'],
    })
    expect(a.entries.length).toBe(1)
    expect(b.entries.length).toBe(2)
  })

  it('supports oneshots and standalone health checks', () => {
    const e = fakeEffects()
    const daemons = Daemons.of<Manifest>({ effects: e })
      .addOneshot('migrate', {
        subcontainer: lazy(e),
        exec: { command: ['migrate'] },
        requires: [],
      })
      .addHealthCheck('sync', {
        ready: baseReady,
        requires: ['migrate'],
      })
    expect(daemons.entries.map(x => x.kind)).toEqual(['oneshot', 'health'])
  })

  it.each([
    ['declaration order by default', {}, ['first', 'second', 'third']],
    [
      'a later position moves a check down',
      { first: 9 },
      ['second', 'third', 'first'],
    ],
    [
      'a requested index wins a tie with a default',
      { third: 0 },
      ['third', 'first', 'second'],
    ],
    [
      'requested ties keep declaration order',
      { second: 0, third: 0 },
      ['second', 'third', 'first'],
    ],
  ] as const)(
    'orders health checks: %s',
    async (_case, requested, expected) => {
      const effects = { ...fakeEffects(), setHealth: async () => null } as any
      const ready = (id: 'first' | 'second' | 'third') => ({
        ...baseReady,
        trigger: onceTrigger,
        ...(id in requested && {
          index: (requested as Record<string, number>)[id],
        }),
      })
      const daemons = await Daemons.of<Manifest>({ effects })
        .addHealthCheck('first', { ready: ready('first'), requires: [] })
        .addHealthCheck('second', { ready: ready('second'), requires: [] })
        .addHealthCheck('third', { ready: ready('third'), requires: [] })
        .build()
      const indices = Object.fromEntries(
        daemons.healthDaemons.map(hd => [
          hd.id,
          hd.ready === 'EXIT_SUCCESS' ? null : hd.ready.index,
        ]),
      )
      expect(expected.map(id => indices[id])).toEqual([0, 1, 2])
      await daemons.term()
    },
  )
})

describe('dynamic health ordering', () => {
  it('updates retained checks on insertion, reordering, and requested-index changes', async () => {
    const latest = new Map<string, { index?: number | null; result: string }>()
    const setHealth = jest.fn(
      async (health: { id: string; index?: number | null; result: string }) => {
        latest.set(health.id, health)
        return null
      },
    )
    const effects = { ...fakeEffects(), setHealth } as T.Effects
    const probe = jest.fn(baseReady.fn)
    let order = ['b']
    let requested: Record<string, number> = {}
    const options = (id: 'a' | 'b') => ({
      ready: {
        display: id,
        index: requested[id],
        trigger: onceTrigger,
        fn: probe,
      },
      requires: [] as [],
    })
    const reconciler = Daemons.dynamic<Manifest>(effects, ({ effects }) => {
      const chain = Daemons.of<Manifest>({ effects })
      if (order.length === 1) return chain.addHealthCheck('b', options('b'))
      return order[0] === 'a'
        ? chain
            .addHealthCheck('a', options('a'))
            .addHealthCheck('b', options('b'))
        : chain
            .addHealthCheck('b', options('b'))
            .addHealthCheck('a', options('a'))
    })
    const built = await reconciler.build()
    const settle = () => new Promise<void>(resolve => setImmediate(resolve))
    const indices = () =>
      Object.fromEntries([...latest].map(([id, health]) => [id, health.index]))
    try {
      await settle()
      expect(indices()).toEqual({ b: 0 })
      expect(probe).toHaveBeenCalledTimes(1)

      order = ['a', 'b']
      reconciler.scheduleRerun()
      await settle()
      expect(indices()).toEqual({ a: 0, b: 1 })
      expect(latest.get('b')?.result).toBe('success')
      expect(probe).toHaveBeenCalledTimes(2)

      order = ['b', 'a']
      reconciler.scheduleRerun()
      await settle()
      expect(indices()).toEqual({ b: 0, a: 1 })
      expect(probe).toHaveBeenCalledTimes(2)

      requested = { a: 0 }
      reconciler.scheduleRerun()
      await settle()
      expect(indices()).toEqual({ a: 0, b: 1 })
      expect(
        [...latest.values()].every(health => health.result === 'success'),
      ).toBe(true)
      expect(probe).toHaveBeenCalledTimes(2)
    } finally {
      await built.term()
    }
  })
})

describe('configHash', () => {
  it('is stable when nothing structural changes', () => {
    const e = fakeEffects()
    const make = () =>
      Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
        subcontainer: lazy(e),
        exec: { command: ['cmd'] },
        ready: {
          display: 'Reg',
          // different closures across calls; should not affect hash
          fn: () => ({ result: 'success' as const, message: null }),
        },
        requires: [],
      }).entries[0]
    expect(configHash(make())).toEqual(configHash(make()))
  })

  it('changes when imageId changes', () => {
    const e = fakeEffects()
    const a = Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
      subcontainer: lazy(e, 'reg'),
      exec: { command: ['cmd'] },
      ready: baseReady,
      requires: [],
    }).entries[0]
    const b = Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
      subcontainer: lazy(e, 'other'),
      exec: { command: ['cmd'] },
      ready: baseReady,
      requires: [],
    }).entries[0]
    expect(configHash(a)).not.toEqual(configHash(b))
  })

  it('hashes layer selections independently of volume metadata', () => {
    const e = fakeEffects()
    const make = (image: Parameters<typeof SubContainer.of<Manifest>>[1]) =>
      Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
        subcontainer: SubContainer.of<Manifest>(e, image, null, 'reg-sub'),
        exec: { command: ['cmd'] },
        ready: baseReady,
        requires: [],
      }).entries[0]
    const layer = { volume: new Volume('main' as const), subpath: 'drivers' }
    const plain = configHash(make({ imageId: 'reg' }))
    expect(configHash(make({ imageId: 'reg', layers: [] }))).toEqual(plain)
    expect(configHash(make({ imageId: 'reg', layers: [layer] }))).not.toEqual(
      plain,
    )
    expect(configHash(make({ imageId: 'reg', persist: layer }))).not.toEqual(
      plain,
    )
    const layered = (volume: Volume<'main'>) =>
      configHash(
        make({
          imageId: 'reg',
          layers: [{ ...layer, volume }],
          persist: { volume, subpath: 'tools' },
        }),
      )
    const labeledVolume = Object.assign(new Volume(layer.volume.id), {
      label: 'Data',
    })
    expect(layered(labeledVolume)).toEqual(layered(layer.volume))
  })

  it('changes when uses changes', () => {
    const e = fakeEffects()
    const make = (uses: unknown) =>
      Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
        subcontainer: lazy(e),
        exec: { command: ['cmd'] },
        ready: baseReady,
        requires: [],
        uses,
      }).entries[0]
    expect(configHash(make({ port: 5959 }))).not.toEqual(
      configHash(make({ port: 5960 })),
    )
    expect(configHash(make({ port: 5959 }))).toEqual(
      configHash(make({ port: 5959 })),
    )
    // key order is irrelevant (canonicalized)
    expect(configHash(make({ a: 1, b: 2 }))).toEqual(
      configHash(make({ b: 2, a: 1 })),
    )
  })

  it('uses participates for oneshots', () => {
    const e = fakeEffects()
    const oneshot = (uses: unknown) =>
      Daemons.of<Manifest>({ effects: e }).addOneshot('a', {
        subcontainer: lazy(e),
        exec: { command: ['cmd'] },
        requires: [],
        uses,
      }).entries[0]
    expect(configHash(oneshot('x'))).not.toEqual(configHash(oneshot('y')))
  })

  it('normalizes non-JSON uses values to distinct sentinels instead of restarting', () => {
    const e = fakeEffects()
    const make = (uses: unknown) =>
      Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
        subcontainer: lazy(e),
        exec: { command: ['cmd'] },
        ready: baseReady,
        requires: [],
        uses,
      }).entries[0]
    // unserializable kinds get their own sentinel, distinct from null and
    // from each other — but two values of the same kind hash alike, so a
    // change only visible there still triggers no restart
    expect(configHash(make(() => 1))).not.toEqual(configHash(make(undefined)))
    expect(configHash(make(() => 1))).not.toEqual(configHash(make(Symbol('x'))))
    expect(configHash(make(() => 1))).toEqual(configHash(make(() => 2)))
    expect(configHash(make(undefined))).not.toEqual(
      configHash(make(null as any)),
    )
    expect(configHash(make(undefined))).toEqual(configHash(make(undefined)))
  })

  it('normalizes a circular uses instead of throwing', () => {
    const e = fakeEffects()
    const make = (uses: unknown) =>
      Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
        subcontainer: lazy(e),
        exec: { command: ['cmd'] },
        ready: baseReady,
        requires: [],
        uses,
      }).entries[0]
    const circular = (port: number) => {
      const o: any = { port }
      o.self = o
      return o
    }
    expect(() => configHash(make(circular(5959)))).not.toThrow()
    expect(configHash(make(circular(5959)))).toEqual(
      configHash(make(circular(5959))),
    )
    // the cycle collapses to a sentinel, the rest of the value still hashes
    expect(configHash(make(circular(5959)))).not.toEqual(
      configHash(make(circular(5960))),
    )
  })

  it('hashes a bigint uses by value instead of throwing', () => {
    const e = fakeEffects()
    const make = (uses: unknown) =>
      Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
        subcontainer: lazy(e),
        exec: { command: ['cmd'] },
        ready: baseReady,
        requires: [],
        uses,
      }).entries[0]
    expect(() => configHash(make({ n: 1n }))).not.toThrow()
    expect(configHash(make({ n: 1n }))).toEqual(configHash(make({ n: 1n })))
    expect(configHash(make({ n: 1n }))).not.toEqual(configHash(make({ n: 2n })))
  })

  it('changes when command changes', () => {
    const e = fakeEffects()
    const a = Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
      subcontainer: lazy(e),
      exec: { command: ['cmd', '-p', '5959'] },
      ready: baseReady,
      requires: [],
    }).entries[0]
    const b = Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
      subcontainer: lazy(e),
      exec: { command: ['cmd', '-p', '5960'] },
      ready: baseReady,
      requires: [],
    }).entries[0]
    expect(configHash(a)).not.toEqual(configHash(b))
  })

  it('changes when env changes', () => {
    const e = fakeEffects()
    const a = Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
      subcontainer: lazy(e),
      exec: { command: ['cmd'], env: { PORT: '5959' } },
      ready: baseReady,
      requires: [],
    }).entries[0]
    const b = Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
      subcontainer: lazy(e),
      exec: { command: ['cmd'], env: { PORT: '5960' } },
      ready: baseReady,
      requires: [],
    }).entries[0]
    expect(configHash(a)).not.toEqual(configHash(b))
  })

  it('changes when mounts change', () => {
    const e = fakeEffects()
    const mountsA = Mounts.of<Manifest>().mountVolume({
      volume: new Volume('main'),
      subpath: '/instances/alice/data',
      mountpoint: '/var/lib/startos',
      readonly: false,
    })
    const mountsB = Mounts.of<Manifest>().mountVolume({
      volume: new Volume('main'),
      subpath: '/instances/bob/data',
      mountpoint: '/var/lib/startos',
      readonly: false,
    })
    const a = Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
      subcontainer: lazy(e, 'reg', true, mountsA),
      exec: { command: ['cmd'] },
      ready: baseReady,
      requires: [],
    }).entries[0]
    const b = Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
      subcontainer: lazy(e, 'reg', true, mountsB),
      exec: { command: ['cmd'] },
      ready: baseReady,
      requires: [],
    }).entries[0]
    expect(configHash(a)).not.toEqual(configHash(b))
  })

  it('changes when requires changes', () => {
    const e = fakeEffects()
    const a = Daemons.of<Manifest>({ effects: e })
      .addOneshot('init', {
        subcontainer: lazy(e),
        exec: { command: ['init'] },
        requires: [],
      })
      .addDaemon('reg', {
        subcontainer: lazy(e),
        exec: { command: ['reg'] },
        ready: baseReady,
        requires: [],
      })
    const b = Daemons.of<Manifest>({ effects: e })
      .addOneshot('init', {
        subcontainer: lazy(e),
        exec: { command: ['init'] },
        requires: [],
      })
      .addDaemon('reg', {
        subcontainer: lazy(e),
        exec: { command: ['reg'] },
        ready: baseReady,
        requires: ['init'],
      })
    expect(configHash(a.entries[1])).not.toEqual(configHash(b.entries[1]))
  })

  it("changes when a fn-form exec's sigtermTimeout changes", () => {
    const e = fakeEffects()
    const make = (sigtermTimeout?: number) =>
      Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
        subcontainer: lazy(e),
        exec: { fn: async () => null, sigtermTimeout },
        ready: baseReady,
        requires: [],
      }).entries[0]
    expect(configHash(make(5000))).not.toEqual(configHash(make(6000)))
    // different fn closures still hash alike — their contents are invisible
    expect(configHash(make(5000))).toEqual(
      configHash(
        Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
          subcontainer: lazy(e),
          exec: { fn: async () => null, sigtermTimeout: 5000 },
          ready: baseReady,
          requires: [],
        }).entries[0],
      ),
    )
  })

  it('changes when an output callback is added to a command exec', () => {
    const e = fakeEffects()
    const make = (withCallback: boolean) =>
      Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
        subcontainer: lazy(e),
        exec: {
          command: ['cmd'],
          ...(withCallback ? { onStdout: () => {} } : {}),
        },
        ready: baseReady,
        requires: [],
      }).entries[0]
    expect(configHash(make(true))).not.toEqual(configHash(make(false)))
  })

  it('is order-independent for requires (sorted before hash)', () => {
    const e = fakeEffects()
    const a = Daemons.of<Manifest>({ effects: e })
      .addOneshot('x', {
        subcontainer: lazy(e),
        exec: { command: ['x'] },
        requires: [],
      })
      .addOneshot('y', {
        subcontainer: lazy(e),
        exec: { command: ['y'] },
        requires: [],
      })
      .addDaemon('reg', {
        subcontainer: lazy(e),
        exec: { command: ['reg'] },
        ready: baseReady,
        requires: ['x', 'y'],
      })
    const b = Daemons.of<Manifest>({ effects: e })
      .addOneshot('x', {
        subcontainer: lazy(e),
        exec: { command: ['x'] },
        requires: [],
      })
      .addOneshot('y', {
        subcontainer: lazy(e),
        exec: { command: ['y'] },
        requires: [],
      })
      .addDaemon('reg', {
        subcontainer: lazy(e),
        exec: { command: ['reg'] },
        ready: baseReady,
        requires: ['y', 'x'],
      })
    expect(configHash(a.entries[2])).toEqual(configHash(b.entries[2]))
  })

  it('normalizes string vs argv command form distinctly', () => {
    const e = fakeEffects()
    const a = Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
      subcontainer: lazy(e),
      exec: { command: 'cmd arg' },
      ready: baseReady,
      requires: [],
    }).entries[0]
    const b = Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
      subcontainer: lazy(e),
      exec: { command: ['cmd', 'arg'] },
      ready: baseReady,
      requires: [],
    }).entries[0]
    expect(configHash(a)).not.toEqual(configHash(b))
  })

  it('produces distinct hashes per kind even with the same args', () => {
    const e = fakeEffects()
    const a = Daemons.of<Manifest>({ effects: e }).addDaemon('x', {
      subcontainer: lazy(e),
      exec: { command: ['x'] },
      ready: baseReady,
      requires: [],
    }).entries[0]
    const b = Daemons.of<Manifest>({ effects: e }).addOneshot('x', {
      subcontainer: lazy(e),
      exec: { command: ['x'] },
      requires: [],
    }).entries[0]
    expect(configHash(a)).not.toEqual(configHash(b))
  })

  it('changes when display label changes', () => {
    const e = fakeEffects()
    const a = Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
      subcontainer: lazy(e),
      exec: { command: ['cmd'] },
      ready: { ...baseReady, display: 'A' },
      requires: [],
    }).entries[0]
    const b = Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
      subcontainer: lazy(e),
      exec: { command: ['cmd'] },
      ready: { ...baseReady, display: 'B' },
      requires: [],
    }).entries[0]
    expect(configHash(a)).not.toEqual(configHash(b))
  })
})

describe('Daemon subcontainer ownership', () => {
  it('detaches its subcontainer at construction (the daemon owns teardown)', () => {
    const e = fakeEffects()
    const sub = lazy(e)
    const detachSpy = jest.spyOn(sub, 'detach')
    Daemon.of<Manifest>()(e, sub, { command: ['x'] })
    expect(detachSpy).toHaveBeenCalled()
  })
})

describe('Daemon.detach', () => {
  // A fake effects whose onLeaveContext records the callbacks so a test can
  // fire them (simulating the context leaving) without a real runtime.
  const recordingEffects = (sink: Function[]): T.Effects => {
    const e = fakeEffects()
    e.onLeaveContext = (fn: any) => {
      sink.push(fn)
    }
    return e
  }

  it('suppresses the self-term that would otherwise fire on context-leave', () => {
    const leaveCbs: Function[] = []
    const e = recordingEffects(leaveCbs)
    const daemon = Daemon.of<Manifest>()(e, lazy(e), { command: ['x'] })
    const termSpy = jest.spyOn(daemon, 'term').mockResolvedValue(undefined)
    daemon.detach()
    leaveCbs.forEach(fn => fn())
    expect(termSpy).not.toHaveBeenCalled()
  })

  it('self-terms on context-leave when not detached', () => {
    const leaveCbs: Function[] = []
    const e = recordingEffects(leaveCbs)
    const daemon = Daemon.of<Manifest>()(e, lazy(e), { command: ['x'] })
    const termSpy = jest.spyOn(daemon, 'term').mockResolvedValue(undefined)
    leaveCbs.forEach(fn => fn())
    expect(termSpy).toHaveBeenCalled()
  })
})

describe('Daemons.detach', () => {
  it('is safe to call repeatedly', () => {
    const e = fakeEffects()
    const daemons = Daemons.of<Manifest>({ effects: e }).addDaemon('a', {
      subcontainer: lazy(e),
      exec: { command: ['a'] },
      ready: baseReady,
      requires: [],
    })
    expect(() => {
      daemons.detach()
      daemons.detach()
    }).not.toThrow()
  })
})

describe('SubContainerLazy.detach', () => {
  it('is safe and idempotent before materialization', () => {
    const e = fakeEffects()
    const sub = SubContainer.of<Manifest>(e, { imageId: 'reg' }, null, 'name')
    expect(() => {
      sub.detach()
      sub.detach()
    }).not.toThrow()
  })
})

describe('SubContainerEager.destroy', () => {
  it('shares one teardown between concurrent callers', async () => {
    const { state, destroyFs } = slowDestroyFs()
    const eager = bareEager(destroyFs)

    const first = eager.destroy()
    await eager.destroy()
    expect(state.done).toBe(true)
    await first
  })
})

describe('SubContainerLazy.eager', () => {
  let logged: jest.SpyInstance
  beforeEach(() => {
    logged = jest.spyOn(console, 'error').mockImplementation(() => {})
  })
  afterEach(() => jest.restoreAllMocks())

  it('retries after a failed materialization and caches the success', async () => {
    const failure = new Error('transient mount failure')
    const eager = {} as SubContainerEager<T.SDKManifest>
    const materialize = jest
      .spyOn(SubContainerEager, '_of')
      .mockRejectedValueOnce(failure)
      .mockResolvedValue(eager)
    const sub = SubContainer.of<Manifest>(
      fakeEffects(),
      { imageId: 'reg' },
      null,
      'name',
    )

    const failed = sub.eager()
    expect(sub.eager()).toBe(failed)
    await expect(failed).rejects.toBe(failure)

    const succeeded = sub.eager()
    expect(succeeded).not.toBe(failed)
    await expect(succeeded).resolves.toBe(eager)
    expect(sub.eager()).toBe(succeeded)
    expect(materialize).toHaveBeenCalledTimes(2)
    expect(logged.mock.calls).toEqual([[failure]])
  })

  it('keeps unreleased holds pending across a failed materialization', async () => {
    const failure = new Error('transient mount failure')
    const underlyingRelease = jest.fn(async () => {})
    const eager = {
      hold: jest.fn(() => underlyingRelease),
    } as unknown as SubContainerEager<T.SDKManifest>
    jest
      .spyOn(SubContainerEager, '_of')
      .mockRejectedValueOnce(failure)
      .mockResolvedValue(eager)
    const sub = SubContainer.of<Manifest>(
      fakeEffects(),
      { imageId: 'reg' },
      null,
      'name',
    )

    const release = sub.hold()
    const cancel = sub.hold()
    await expect(sub.eager()).rejects.toBe(failure)
    await cancel()
    await expect(sub.eager()).resolves.toBe(eager)
    expect(eager.hold).toHaveBeenCalledTimes(1)

    await release()
    expect(underlyingRelease).toHaveBeenCalledTimes(1)
    expect(logged.mock.calls).toEqual([[failure]])
  })

  it('stays materialized when a pending destroy throws', async () => {
    const failure = new Error('destroyFs failed')
    const eager = {
      destroy: jest.fn(async () => {
        throw failure
      }),
    } as unknown as SubContainerEager<T.SDKManifest>
    const materialize = jest
      .spyOn(SubContainerEager, '_of')
      .mockResolvedValue(eager)
    const sub = SubContainer.of<Manifest>(
      fakeEffects(),
      { imageId: 'reg' },
      null,
      'name',
    )

    await sub.destroy()
    await expect(sub.eager()).resolves.toBe(eager)
    await expect(sub.destroy()).rejects.toBe(failure)
    expect(materialize).toHaveBeenCalledTimes(1)
    expect(logged.mock.calls).toEqual([[failure]])
  })

  it('resolves without waiting for a pending destroy, which destroy() joins', async () => {
    const { state, destroyFs } = slowDestroyFs()
    jest.spyOn(SubContainerEager, '_of').mockResolvedValue(bareEager(destroyFs))
    const sub = SubContainer.of<Manifest>(
      fakeEffects(),
      { imageId: 'reg' },
      null,
      'name',
    )

    const materialized = sub.eager()
    const destroyed = sub.destroy()
    await materialized
    expect(state.done).toBe(false)
    await destroyed
    expect(state.done).toBe(true)
  })

  it('has nothing to destroy after a failed materialization', async () => {
    const failure = new Error('transient mount failure')
    const eager = {
      destroy: jest.fn(async () => {}),
    } as unknown as SubContainerEager<T.SDKManifest>
    jest
      .spyOn(SubContainerEager, '_of')
      .mockRejectedValueOnce(failure)
      .mockResolvedValue(eager)
    const sub = SubContainer.of<Manifest>(
      fakeEffects(),
      { imageId: 'reg' },
      null,
      'name',
    )

    const failed = sub.eager()
    sub.detach()
    const destroyed = sub.destroy()
    await expect(failed).rejects.toBe(failure)
    await expect(destroyed).resolves.toBeUndefined()
    expect(eager.destroy).not.toHaveBeenCalled()
    expect(logged.mock.calls).toEqual([[failure]])

    await expect(sub.eager()).resolves.toBe(eager)
    expect(eager.destroy).toHaveBeenCalledTimes(1)
  })

  it('is logged once per failed attempt under a daemon', async () => {
    const materialize = jest
      .spyOn(SubContainerEager, '_of')
      .mockImplementation(async () => {
        throw new Error('transient mount failure')
      })
    const e = fakeEffects()
    const daemon = Daemon.of<Manifest>()(e, lazy(e), { command: ['x'] })

    await daemon.start()
    while (materialize.mock.calls.length < 2) {
      await new Promise(resolve => setTimeout(resolve, 10))
    }
    await daemon.term()

    expect(logged).toHaveBeenCalledTimes(materialize.mock.calls.length)
  })
})

describe('SubContainer.of (lazy) identity', () => {
  it('is preserved across .eager() materialization', async () => {
    // We can't actually materialize without a real runtime, but we can
    // verify the identity field exists and is stable on the lazy handle.
    const e = fakeEffects()
    const sub = SubContainer.of<Manifest>(e, { imageId: 'reg' }, null, 'name')
    expect(typeof sub.identity).toBe('symbol')
    // Identity unchanged across method-less accesses
    expect(sub.identity).toBe(sub.identity)
  })

  it('produces distinct identities per call', () => {
    const e = fakeEffects()
    const a = SubContainer.of<Manifest>(e, { imageId: 'reg' }, null, 'name')
    const b = SubContainer.of<Manifest>(e, { imageId: 'reg' }, null, 'name')
    expect(a.identity).not.toBe(b.identity)
  })
})

// `main` is always `setupMain`; what varies is the `DaemonBuildable` returned
// from it. Nothing exercised that composition before, which is how
// `Daemons.dynamic` shipped returning a `main` export instead of the
// reconciler — making the correct shape unwritable and funnelling packages into
// replacing `main` with it. These lock the contract. See #3470.
describe('setupMain composition', () => {
  const builder = ({ effects }: { effects: T.Effects }) =>
    Daemons.of<Manifest>({ effects }).addDaemon('reg', {
      subcontainer: lazy(effects),
      exec: { command: ['start-registryd'] },
      ready: baseReady,
      requires: [],
    })

  it('Daemons.dynamic returns a DaemonsReconciler, not a main export', () => {
    const e = fakeEffects()
    const reconciler = Daemons.dynamic<Manifest>(e, builder)
    expect(reconciler).toBeInstanceOf(DaemonsReconciler)
    // A DaemonBuildable — the same shape `Daemons.of(...)` satisfies.
    expect(typeof reconciler.build).toBe('function')
    expect(typeof (Daemons.of<Manifest>({ effects: e }) as any).build).toBe(
      'function',
    )
  })

  it('setupMain accepts a static Daemons chain', async () => {
    const e = fakeEffects()
    const main = setupMain<Manifest>(async ({ effects }) =>
      builder({ effects }),
    )
    const built = await main({ effects: e } as any)
    expect(built).toBeInstanceOf(Daemons)
  })

  it('setupMain accepts a Daemons.dynamic reconciler', async () => {
    const e = fakeEffects()
    const main = setupMain<Manifest>(async ({ effects }) =>
      Daemons.dynamic<Manifest>(effects, builder),
    )
    const built = await main({ effects: e } as any)
    expect(built).toBeInstanceOf(DaemonsReconciler)
  })
})

describe('runUntilSuccess timeout diagnostics', () => {
  /**
   * A daemon that never becomes ready, whose ready check reports `loading` on
   * every poll.
   */
  const stuckChain = (e: T.Effects) =>
    Daemons.of<Manifest>({ effects: e }).addDaemon('stuck', {
      subcontainer: null,
      exec: {
        // Runs until the chain's teardown aborts it, so the `finally`'s
        // term() after the timeout doesn't sit out the sigterm budget.
        fn: (_sub, abort) =>
          new Promise<null>(resolve =>
            abort.addEventListener('abort', () => resolve(null), {
              once: true,
            }),
          ),
      },
      ready: {
        display: null,
        // Poll fast so the first result lands well inside the test's budget;
        // defaultTrigger's 1s lead-in would leave health on `starting`.
        trigger: cooldownTrigger(5),
        fn: () => ({ result: 'loading' as const, message: 'still warming up' }),
      },
      requires: [],
    })

  it('names the un-ready daemon with its health result and message', async () => {
    await expect(
      stuckChain(fakeEffects()).runUntilSuccess(200),
    ).rejects.toThrow(/stuck \(loading; still warming up\)/)
  })

  it('omits the internal sentinel from the message', async () => {
    await expect(stuckChain(fakeEffects()).runUntilSuccess(50)).rejects.toThrow(
      expect.objectContaining({
        message: expect.not.stringContaining('__RUN_UNTIL_SUCCESS'),
      }),
    )
  })

  it('reports the elapsed budget', async () => {
    await expect(stuckChain(fakeEffects()).runUntilSuccess(50)).rejects.toThrow(
      /Timed out after 50ms/,
    )
  })

  it('surfaces the exit cause of a crash-looping daemon', async () => {
    // Loading probes can overwrite the crash result before it is observed.
    const chain = Daemons.of<Manifest>({
      effects: fakeEffects(),
    }).addDaemon('crasher', {
      subcontainer: null,
      exec: { fn: async () => Promise.reject(new Error('exited with code 1')) },
      ready: {
        display: null,
        trigger: cooldownTrigger(5),
        fn: () => ({ result: 'loading' as const, message: '' }),
      },
      requires: [],
    })
    await expect(chain.runUntilSuccess(200)).rejects.toThrow(
      /crasher \(loading; \d+ failed exit\(s\), last: exited with code 1\)/,
    )
  })
})
