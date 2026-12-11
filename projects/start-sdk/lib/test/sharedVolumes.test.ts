import * as cp from 'child_process'
import { EventEmitter } from 'events'
import * as fs from 'fs/promises'
import * as T from '@start9labs/start-core/types'
import { getSharedVolumes } from '@start9labs/start-core/util'
import { StartSdk } from '../StartSdk'
import { Mounts } from '../mainFn/Mounts'
import { Volume } from '../util/Volume'
import { onceTrigger } from '../trigger'
import { configHash, Daemons } from '../mainFn/Daemons'
import { setupManifest } from '../manifest/setupManifest'
import { SubContainer } from '../util/SubContainer'
import * as subcontainers from '../util/SubContainer'

jest.mock('fs/promises', () => ({
  ...jest.requireActual('fs/promises'),
  stat: jest.fn(),
  mkdir: jest.fn(),
  copyFile: jest.fn(),
  rm: jest.fn(),
}))

jest.mock('child_process', () => ({
  ...jest.requireActual('child_process'),
  spawn: jest.fn(),
}))

type Manifest = T.SDKManifest & { sharedVolumes: true }
const id = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'
const options = {
  id,
  mountpoint: '/media/music',
  subpath: 'albums',
  readonly: true,
}
const essential = () => Mounts.of<Manifest>().mountSharedVolume(options)
const sharedSource = { kind: 'sharedVolume', id } as const
/** The host `mount` request for `options` in a subcontainer. */
const mountCall = (subcontainer: string, extra: object = {}) => ({
  subcontainer,
  mountpoint: options.mountpoint,
  source: sharedSource,
  subpath: 'albums',
  readonly: true,
  filetype: 'directory',
  idmap: [],
  ...extra,
})

function context() {
  return {
    onLeaveContext: jest.fn(),
    isInContext: true,
    constRetry: jest.fn(),
    subcontainer: {
      createFs: jest.fn(async () => ['/rootfs', 'guid']),
      destroyFs: jest.fn(async () => null),
    },
    mount: jest.fn(
      async (): Promise<T.MountResult> => ({
        kind: 'mounted',
        attachment: 'attachment',
      }),
    ),
    getSharedVolumes: jest.fn(),
  } as unknown as T.Effects
}

beforeEach(() => {
  jest.mocked(fs.stat).mockRejectedValue(new Error('ENOENT'))
  jest.mocked(fs.mkdir).mockResolvedValue(undefined)
  jest.mocked(fs.copyFile).mockResolvedValue(undefined)
  jest.mocked(fs.rm).mockResolvedValue(undefined)
  jest
    .spyOn(subcontainers, 'execFile')
    .mockResolvedValue({ stdout: '', stderr: '' })
  jest.mocked(cp.spawn).mockImplementation(() => {
    const leader = new EventEmitter()
    return Object.assign(leader, {
      kill: jest.fn(() => {
        queueMicrotask(() => leader.emit('exit', 0))
        return true
      }),
    }) as unknown as cp.ChildProcessWithoutNullStreams
  })
})

afterEach(() => jest.restoreAllMocks())

test('shared mounts are immutable, preserve IDs and access mode, and survive other builder calls', () => {
  const empty = Mounts.of<Manifest>()
  const shared = empty.mountSharedVolume(options)
  const built = shared
    .mountVolume({
      volume: new Volume('main'),
      mountpoint: '/data',
      subpath: null,
      readonly: false,
    })
    .mountAssets({ mountpoint: '/assets', subpath: null })
    .mountDependency({
      dependencyId: 'peer',
      volumeId: 'main',
      mountpoint: '/peer',
      subpath: null,
      readonly: true,
    })
    .build()
  expect(empty.build()).toEqual([])
  expect(shared.build()).toEqual([
    {
      mountpoint: options.mountpoint,
      options: {
        source: sharedSource,
        subpath: 'albums',
        readonly: true,
        filetype: 'directory',
        idmap: [],
      },
    },
  ])
  expect(built.map(m => m.options.source.kind)).toEqual([
    'volume',
    'assets',
    'sharedVolume',
    'dependency',
  ])
  expect(built.find(m => m.options.source.kind === 'sharedVolume')).toEqual(
    shared.build()[0],
  )
})

test('shared-volume declarations participate in daemon config hashes without materialization', () => {
  const effects = context()
  const hash = (mountOptions: subcontainers.SharedVolumeMountOptions) => {
    const subcontainer = SubContainer.of<Manifest>(
      effects,
      { imageId: 'main' },
      Mounts.of<Manifest>().mountSharedVolume(mountOptions),
      'music',
    )
    const builder = Daemons.of<Manifest>({ effects }).addDaemon('music', {
      subcontainer,
      exec: { command: ['music-server'] },
      ready: {
        display: 'Music',
        fn: async () => ({ result: 'success', message: null }),
      },
      requires: [],
    })
    return configHash(builder.entries[0])
  }
  expect(hash(options)).toBe(hash({ ...options }))
  for (const changed of [
    { readonly: false },
    { subpath: 'other' },
    { id: 'another' },
    { idmap: [{ fromId: 1000, toId: 33 }] },
  ]) {
    expect(hash({ ...options, ...changed })).not.toBe(hash(options))
  }
  expect(effects.subcontainer.createFs).not.toHaveBeenCalled()
})

test('essential shared mounts materialize through the same optional mount primitive', async () => {
  const effects = context()
  const sub = await SubContainer.eager(
    effects,
    { imageId: 'main' },
    essential(),
    'test',
  )
  try {
    expect(effects.mount).toHaveBeenCalledWith(mountCall('guid'))
  } finally {
    await sub.destroy()
  }
})

test('every mount builder defaults an omitted subpath to the whole resource', () => {
  const built = Mounts.of<Manifest>()
    .mountVolume({
      volume: new Volume('main'),
      mountpoint: '/data',
      readonly: false,
    })
    .mountAssets({ mountpoint: '/assets' })
    .mountDependency({
      dependencyId: 'peer',
      volumeId: 'main',
      mountpoint: '/peer',
      readonly: true,
    })
    .mountSharedVolume({ id, mountpoint: '/media', readonly: true })
    .build()
  expect(built.map(m => m.options.subpath)).toEqual([null, null, null, null])
})

test('shared-volume idmaps reach the mount effect with dependency-mount defaults', async () => {
  const idmap = [{ fromId: 1000, toId: 33 }]
  const normalized = [{ fromId: 1000, toId: 33, range: 1 }]
  expect(
    Mounts.of<Manifest>()
      .mountSharedVolume({ ...options, idmap })
      .build()[0].options,
  ).toEqual({
    source: sharedSource,
    subpath: 'albums',
    readonly: true,
    filetype: 'directory',
    idmap: normalized,
  })
  expect(
    Mounts.of<Manifest>()
      .mountDependency({
        dependencyId: 'peer',
        volumeId: 'main',
        mountpoint: '/peer',
        subpath: null,
        readonly: true,
        idmap,
      })
      .build()[0].options,
  ).toMatchObject({ idmap: normalized })
  const effects = context()
  const sub = await SubContainer.eager(
    effects,
    { imageId: 'main' },
    Mounts.of<Manifest>().mountSharedVolume({ ...options, idmap }),
    'test',
  )
  try {
    expect(effects.mount).toHaveBeenCalledWith(
      mountCall('guid', { idmap: normalized }),
    )
    await sub.tryMountSharedVolume({
      ...options,
      mountpoint: '/media/other',
      idmap: [{ fromId: 1000, toId: 33, range: 2 }],
    })
    expect(effects.mount).toHaveBeenLastCalledWith(
      mountCall('guid', {
        mountpoint: '/media/other',
        idmap: [{ fromId: 1000, toId: 33, range: 2 }],
      }),
    )
  } finally {
    await sub.destroy()
  }
})

test.each(['volume', 'assets', 'dependency', 'shared'] as const)(
  'shared mountpoints conflict with %s mounts',
  kind => {
    let mounts = essential()
    if (kind === 'volume')
      mounts = mounts.mountVolume({
        volume: new Volume('main'),
        subpath: null,
        mountpoint: options.mountpoint,
        readonly: false,
      })
    if (kind === 'assets')
      mounts = mounts.mountAssets({
        subpath: null,
        mountpoint: options.mountpoint,
      })
    if (kind === 'dependency')
      mounts = mounts.mountDependency({
        dependencyId: 'peer',
        volumeId: 'main',
        subpath: null,
        mountpoint: options.mountpoint,
        readonly: true,
      })
    if (kind === 'shared')
      mounts = mounts.mountSharedVolume({ ...options, id: 'another' })
    expect(() => mounts.build()).toThrow('cannot mount more than once')
  },
)

test.each([
  'media/music',
  '/media//music',
  '/media/./music',
  '/media/albums/../music',
])(
  'equivalent mount destination %s cannot overmount a declaration',
  mountpoint => {
    expect(() =>
      essential()
        .mountVolume({
          volume: new Volume('main'),
          mountpoint,
          subpath: null,
          readonly: false,
        })
        .build(),
    ).toThrow('cannot mount more than once')
  },
)

test.each(['eager', 'lazy'] as const)(
  '%s optional mount delegates to one host mount and preserves original mountpoint',
  async kind => {
    const effects = context()
    const sub =
      kind === 'eager'
        ? await SubContainer.eager<Manifest>(
            effects,
            { imageId: 'main' },
            null,
            'test',
          )
        : SubContainer.of<Manifest>(effects, { imageId: 'main' }, null, 'test')
    try {
      expect(sub.dependsOnSharedVolumes).toBe(false)
      await expect(sub.tryMountSharedVolume(options)).resolves.toEqual({
        kind: 'mounted',
        attachment: 'attachment',
      })
      expect(effects.mount).toHaveBeenCalledTimes(1)
      expect(effects.mount).toHaveBeenCalledWith(mountCall('guid'))
      expect(sub.dependsOnSharedVolumes).toBe(true)
    } finally {
      await sub.destroy()
    }
  },
)

test('package volume and shared-volume mounts each make one host request and no SDK binds', async () => {
  jest.mocked(fs.stat).mockResolvedValue({
    isFile: () => false,
  } as Awaited<ReturnType<typeof fs.stat>>)
  const effects = context()
  const sub = await SubContainer.eager<Manifest>(
    effects,
    { imageId: 'main' },
    Mounts.of<Manifest>().mountVolume({
      volume: new Volume('main'),
      mountpoint: '/data',
      subpath: null,
      readonly: false,
    }),
    'test',
  )
  try {
    await sub.tryMountSharedVolume(options)
    const binds = jest
      .mocked(subcontainers.execFile)
      .mock.calls.filter(
        ([command, args]) =>
          command === 'start-container' && args?.[0] === 'bind-mount',
      )
    expect(binds).toHaveLength(0)
    expect(effects.mount).toHaveBeenCalledTimes(2)
    expect(effects.mount).toHaveBeenNthCalledWith(1, {
      subcontainer: 'guid',
      mountpoint: '/data',
      source: { kind: 'volume', id: 'main' },
      subpath: null,
      readonly: false,
      filetype: 'directory',
      idmap: [],
    })
    expect(effects.mount).toHaveBeenNthCalledWith(2, mountCall('guid'))
  } finally {
    await sub.destroy()
  }
})

test('each shared remount delegates once without SDK binds or unmounts', async () => {
  const effects = context()
  jest
    .mocked(effects.mount)
    .mockResolvedValueOnce({ kind: 'mounted', attachment: 'attachment' })
    .mockResolvedValueOnce({ kind: 'unavailable', reason: 'sourceUnavailable' })
    .mockResolvedValueOnce({ kind: 'mounted', attachment: 'attachment' })
  const sub = await SubContainer.eager<Manifest>(
    effects,
    { imageId: 'main' },
    null,
    'test',
  )
  try {
    await sub.tryMountSharedVolume(options)
    await sub.tryMountSharedVolume({
      ...options,
      mountpoint: '/media//./music',
    })
    await sub.tryMountSharedVolume(options)
    const calls = jest.mocked(subcontainers.execFile).mock.calls
    const binds = calls.filter(
      ([command, args]) =>
        command === 'start-container' && args?.[0] === 'bind-mount',
    )
    expect(binds).toEqual([])
    expect(effects.mount).toHaveBeenCalledTimes(3)
    expect(calls.filter(([command]) => command === 'umount')).toEqual([])
  } finally {
    await sub.destroy()
  }
})

test('an in-flight shared bind holds the subcontainer until it completes', async () => {
  const effects = context()
  let release!: (value: T.MountResult) => void
  let started!: () => void
  const ready = new Promise<void>(resolve => (started = resolve))
  jest.mocked(effects.mount).mockImplementation(() => {
    started()
    return new Promise(resolve => (release = resolve))
  })
  const sub = await SubContainer.eager<Manifest>(
    effects,
    { imageId: 'main' },
    null,
    'test',
  )
  const mounting = sub.tryMountSharedVolume(options)
  await ready
  await sub.destroy()
  expect(effects.subcontainer.destroyFs).not.toHaveBeenCalled()
  release({ kind: 'mounted', attachment: 'attachment' })
  await mounting
  expect(effects.subcontainer.destroyFs).toHaveBeenCalledWith({ guid: 'guid' })
})

test('a rejected host request never falls back to an SDK bind', async () => {
  const effects = context()
  const revoked = new Error('shared-volume grant revoked')
  jest.mocked(effects.mount).mockRejectedValue(revoked)
  const sub = await SubContainer.eager<Manifest>(
    effects,
    { imageId: 'main' },
    null,
    'test',
  )
  try {
    await expect(sub.tryMountSharedVolume(options)).rejects.toBe(revoked)
    const binds = jest
      .mocked(subcontainers.execFile)
      .mock.calls.filter(
        ([command, args]) =>
          command === 'start-container' && args?.[0] === 'bind-mount',
      )
    expect(binds).toEqual([])
  } finally {
    await sub.destroy()
  }
})

test.each(['sourceUnavailable', 'timeout'] as const)(
  'optional %s is an outcome and the affected workload is not launched',
  async reason => {
    const effects = context()
    jest
      .mocked(effects.mount)
      .mockResolvedValue({ kind: 'unavailable', reason })
    const sub = SubContainer.of<Manifest>(
      effects,
      { imageId: 'main' },
      null,
      'test',
    )
    const launch = jest.spyOn(sub, 'launch')
    try {
      const result = await sub.tryMountSharedVolume(options)
      if (result.kind === 'mounted') await sub.launch(['music-server'])
      expect(result).toEqual({ kind: 'unavailable', reason })
      expect(sub.dependsOnSharedVolumes).toBe(true)
      expect(launch).not.toHaveBeenCalled()
      expect(effects.subcontainer.destroyFs).not.toHaveBeenCalled()
    } finally {
      await sub.destroy()
    }
  },
)

test.each(['sourceUnavailable', 'timeout'] as const)(
  'essential %s rejects construction and tears down the subcontainer',
  async reason => {
    const effects = context()
    jest
      .mocked(effects.mount)
      .mockResolvedValue({ kind: 'unavailable', reason })
    await expect(
      SubContainer.eager(effects, { imageId: 'main' }, essential(), 'test'),
    ).rejects.toThrow(`Essential shared volume ${id} unavailable (${reason})`)
    expect(effects.subcontainer.destroyFs).toHaveBeenCalledWith({
      guid: 'guid',
    })
  },
)

test.each(['Authorization', 'InvalidRequest', 'Filesystem'])(
  'optional and essential mounts propagate %s errors',
  async message => {
    const effects = context()
    const error = new Error(message)
    jest.mocked(effects.mount).mockRejectedValue(error)
    const sub = await SubContainer.eager<Manifest>(
      effects,
      { imageId: 'main' },
      null,
      'test',
    )
    try {
      await expect(sub.tryMountSharedVolume(options)).rejects.toBe(error)
    } finally {
      await sub.destroy()
    }
    await expect(
      SubContainer.eager(effects, { imageId: 'main' }, essential(), 'test'),
    ).rejects.toBe(error)
  },
)

test('invalid traversal cannot prepare a directory outside the subcontainer', async () => {
  const effects = context()
  const sub = await SubContainer.eager<Manifest>(
    effects,
    { imageId: 'main' },
    null,
    'test',
  )
  jest.mocked(fs.mkdir).mockClear()
  try {
    await expect(
      sub.tryMountSharedVolume({ ...options, mountpoint: '../../outside' }),
    ).rejects.toThrow('within the subcontainer')
    expect(fs.mkdir).not.toHaveBeenCalled()
    expect(effects.mount).not.toHaveBeenCalled()
  } finally {
    await sub.destroy()
  }
})

test('dynamic recovery recreates an optional consumer and remounts after an equal-metadata invalidation', async () => {
  const effects = context()
  effects.child = () => ({ ...effects })
  effects.setHealth = jest.fn(async () => null)
  let callback: (() => void) | undefined
  jest.mocked(effects.getSharedVolumes).mockImplementation(async opts => {
    callback = opts.callback
    return [
      {
        id,
        name: 'Media',
        readonly: true,
        availability: 'available',
        kind: 'local',
      },
    ]
  })
  let created = 0
  jest
    .mocked(effects.subcontainer.createFs)
    .mockImplementation(async () => [`/rootfs/${++created}`, `guid-${created}`])
  jest
    .mocked(effects.mount)
    .mockResolvedValueOnce({ kind: 'unavailable', reason: 'sourceUnavailable' })
    .mockResolvedValue({ kind: 'mounted', attachment: 'attachment' })
  const reconciler = Daemons.dynamic<Manifest>(effects, async ({ effects }) => {
    await getSharedVolumes(effects).const()
    const sub = SubContainer.of<Manifest>(
      effects,
      { imageId: 'main' },
      null,
      'optional',
    )
    return Daemons.of<Manifest>({ effects }).addDaemon('optional', {
      subcontainer: sub,
      exec: {
        fn: async (container, abort) => {
          await container!.tryMountSharedVolume(options)
          await new Promise<void>(resolve => {
            if (abort.aborted) resolve()
            else
              abort.addEventListener('abort', () => resolve(), { once: true })
          })
          return null
        },
      },
      ready: {
        display: 'Optional',
        fn: () => ({ result: 'success', message: null }),
        trigger: onceTrigger,
      },
      requires: [],
    })
  })
  const built = await reconciler.build()
  const waitForMounts = async (count: number) => {
    for (let i = 0; i < 100; i++) {
      if (jest.mocked(effects.mount).mock.calls.length >= count) return
      await new Promise(resolve => setImmediate(resolve))
    }
    throw new Error(`expected ${count} shared-volume mount attempts`)
  }
  try {
    await waitForMounts(1)
    callback!()
    await waitForMounts(2)
    expect(effects.subcontainer.createFs).toHaveBeenCalledTimes(2)
    expect(effects.mount).toHaveBeenNthCalledWith(1, mountCall('guid-1'))
    expect(effects.mount).toHaveBeenNthCalledWith(2, mountCall('guid-2'))
    expect(effects.subcontainer.destroyFs).toHaveBeenCalledWith({
      guid: 'guid-1',
    })
  } finally {
    await built.term()
  }
})

test('listing preserves readonly, stable IDs and renamed sources through once, const, and watch', async () => {
  const effects = context()
  let callback: (() => void) | undefined
  let volumes: T.GrantedSharedVolume[] = [
    {
      id,
      name: 'Music',
      readonly: true,
      availability: 'unknown',
      kind: 'network',
    },
  ]
  jest.mocked(effects.getSharedVolumes).mockImplementation(async opts => {
    callback = opts.callback
    return volumes
  })
  const reader = getSharedVolumes(effects)
  await expect(reader.once()).resolves.toEqual(volumes)
  expect(callback).toBeUndefined()
  await expect(reader.const()).resolves.toEqual(volumes)
  volumes = [
    {
      id,
      name: 'Albums',
      readonly: false,
      availability: 'available',
      kind: 'network',
    },
  ]
  callback!()
  await new Promise(resolve => setImmediate(resolve))
  expect(effects.constRetry).toHaveBeenCalledTimes(1)
  const abort = new AbortController()
  const watch = reader.watch(abort.signal)
  expect((await watch.next()).value).toEqual(volumes)
  const next = watch.next()
  volumes = [{ ...volumes[0], availability: 'unavailable' }]
  callback!()
  expect((await next).value).toEqual(volumes)
  abort.abort()
  await expect(watch.next()).rejects.toMatchObject({ name: 'AbortedError' })
})

test('the SDK convenience APIs require manifest opt-in at compile time', () => {
  const manifest = setupManifest({
    id: 'test',
    title: '',
    license: '',
    packageRepo: '',
    upstreamRepo: '',
    marketingUrl: '',
    donationUrl: null,
    description: { short: '', long: '' },
    images: {},
    volumes: [],
  })
  const sdk = StartSdk.of().withManifest(manifest).build(true)
  const enabled = StartSdk.of()
    .withManifest(setupManifest({ ...manifest, sharedVolumes: true }))
    .build(true)
  const effects = context()
  if (false) {
    // @ts-expect-error Shared volumes require manifest opt-in.
    sdk.getSharedVolumes(effects)
    // @ts-expect-error Essential shared mounts require manifest opt-in.
    Mounts.of<typeof manifest>().mountSharedVolume(options)
    enabled.getSharedVolumes(effects)
    Mounts.of<typeof enabled.manifest>().mountSharedVolume(options)
  }
  expect(enabled.getSharedVolumes(effects)).toBeDefined()
})
