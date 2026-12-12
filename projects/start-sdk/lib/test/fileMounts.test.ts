import * as fs from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { FileMounts, hasFileMounts } from '../util/fileMounts'
import { FileHelper } from '../util/fileHelper'
import { PathQueue } from '../util/PathQueue'

let dir: string
let source: string
let target: string
let mounts: FileMounts
let rebind: jest.Mock<Promise<boolean>, []>
async function relink(from: string, to: string) {
  const temp = `${to}.next`
  await fs.link(from, temp)
  try {
    await fs.rename(temp, to)
  } finally {
    await fs.rm(temp, { force: true })
  }
}
const relinking = (from: string, to: string) => async () => {
  await relink(from, to)
  return true
}
beforeEach(async () => {
  dir = await fs.mkdtemp(join(tmpdir(), 'file-mount-'))
  source = join(dir, 'source')
  target = join(dir, 'target')
  await fs.writeFile(source, 'old')
  await fs.link(source, target)
  mounts = new FileMounts()
  rebind = jest.fn(relinking(source, target))
  await mounts.add(source, target, rebind)
  rebind.mockClear()
})
afterEach(async () => {
  await mounts.close()
  await fs.rm(dir, { recursive: true, force: true })
})

test('writes await refresh and repeated replacements update every mounted view', async () => {
  const second = join(dir, 'second')
  await fs.link(source, second)
  await mounts.add(source, second, relinking(source, second))
  const file = FileHelper.string(source)
  for (const value of ['one', 'two', 'three']) {
    await file.write({} as any, value)
    expect(await fs.readFile(target, 'utf8')).toBe(value)
    expect(await fs.readFile(second, 'utf8')).toBe(value)
  }
  expect(rebind).toHaveBeenCalledTimes(3)
})

test('reads reconcile before emitting a changed const', async () => {
  const context = {
    isInContext: true,
    onLeaveContext: () => {},
    constRetry: jest.fn(),
  } as any
  const file = FileHelper.string(source)
  expect(await file.read().const(context)).toBe('old')
  const temp = join(dir, 'temp')
  await fs.writeFile(temp, 'new')
  await fs.rename(temp, source)
  expect(await file.read().once()).toBe('new')
  expect(await fs.readFile(target, 'utf8')).toBe('new')
  for (let i = 0; i < 100 && !context.constRetry.mock.calls.length; i++) {
    await new Promise(resolve => setTimeout(resolve, 10))
  }
  expect(context.constRetry).toHaveBeenCalled()
  context.isInContext = false
})

test('refresh failures block commands until a retry succeeds', async () => {
  let fail = true
  const errors = jest.spyOn(console, 'error').mockImplementation(() => {})
  rebind.mockImplementation(async () => {
    if (fail) throw new Error('rebind failed')
    await relink(source, target)
    return true
  })
  try {
    const file = FileHelper.string(source)
    await expect(file.write({} as any, 'new')).rejects.toThrow('rebind failed')
    await expect(file.read().once()).rejects.toThrow('rebind failed')
    expect(await fs.readFile(source, 'utf8')).toBe('new')
    await expect(mounts.sync()).rejects.toThrow('rebind failed')
    expect(await fs.readFile(target, 'utf8')).toBe('old')
    fail = false
    await mounts.sync()
    expect(await fs.readFile(target, 'utf8')).toBe('new')
  } finally {
    errors.mockRestore()
  }
})

test('sync awaits startd even if the source is missing', async () => {
  await fs.rm(source)
  rebind.mockResolvedValueOnce(true)
  await mounts.sync()
  expect(rebind).toHaveBeenCalledTimes(1)
})

test('reads and mount sync inside update reenter the queue', async () => {
  const file = FileHelper.string(source)
  await file.update({} as any, async current => {
    expect(await file.read().once()).toBe(current)
    await mounts.sync()
    return `${current}-outer`
  })
  expect(await file.read().once()).toBe('old-outer')
  expect(await fs.readFile(target, 'utf8')).toBe('old-outer')
})

test('writes await a file mount even when its target is not visible to the SDK', async () => {
  const fileMounts = new FileMounts()
  const view = join(dir, 'container-view')
  try {
    await fileMounts.add(
      source,
      join(dir, 'other-root', 'view'),
      relinking(source, view),
    )
    await FileHelper.string(source).write({} as any, 'new')
    expect(await fs.readFile(view, 'utf8')).toBe('new')
  } finally {
    await fileMounts.close()
  }
})

test('an attachment without a file watch is not registered', async () => {
  await mounts.close()
  await mounts.add(source, target, async () => false)
  expect(hasFileMounts(source)).toBe(false)
})

test('teardown unregisters mounts', async () => {
  expect(hasFileMounts(source)).toBe(true)
  await mounts.close()
  expect(hasFileMounts(source)).toBe(false)
  await FileHelper.string(source).write({} as any, 'new')
  await mounts.sync()
  expect(rebind).not.toHaveBeenCalled()
  expect(await fs.readFile(target, 'utf8')).toBe('old')
})

test('teardown waits for in-flight refreshes', async () => {
  let enter!: () => void
  let finish!: () => void
  const entered = new Promise<void>(resolve => {
    enter = resolve
  })
  const blocked = new Promise<void>(resolve => {
    finish = resolve
  })
  rebind.mockImplementation(async () => {
    enter()
    await blocked
    await relink(source, target)
    return true
  })
  const temp = join(dir, 'temp')
  await fs.writeFile(temp, 'new')
  await fs.rename(temp, source)
  const syncing = mounts.sync()
  await entered
  let closed = false
  const closing = mounts.close().then(() => {
    closed = true
  })
  await new Promise(resolve => setTimeout(resolve, 10))
  expect(closed).toBe(false)
  finish()
  await Promise.all([syncing, closing])
  expect(rebind).toHaveBeenCalledTimes(1)
  expect(hasFileMounts(source)).toBe(false)
})

test('retargeting a mountpoint stops refreshes from its previous source', async () => {
  const queue = new PathQueue()
  const retargeted = new FileMounts(queue)
  const view = join(dir, 'view')
  const other = join(dir, 'other')
  await fs.writeFile(other, 'other')
  await fs.link(source, view)
  const rebindSource = jest.fn(relinking(source, view))
  const rebindOther = jest.fn(relinking(other, view))
  try {
    await queue.run(view, () => retargeted.add(source, view, rebindSource))
    await queue.run(view, () => retargeted.add(other, view, rebindOther))
    rebindSource.mockClear()
    rebindOther.mockClear()
    await FileHelper.string(source).write({} as any, 'new')
    expect(rebindSource).not.toHaveBeenCalled()
    expect(await fs.readFile(view, 'utf8')).toBe('other')
    await FileHelper.string(other).write({} as any, 'updated')
    expect(rebindOther).toHaveBeenCalledTimes(1)
    expect(await fs.readFile(view, 'utf8')).toBe('updated')
    await queue.run(view, async () => retargeted.retire(view))
    await FileHelper.string(other).write({} as any, 'detached')
    expect(rebindOther).toHaveBeenCalledTimes(1)
    expect(hasFileMounts(other)).toBe(false)
  } finally {
    await retargeted.close()
  }
})

test('refreshes wait for the mount running at their target', async () => {
  const queue = new PathQueue()
  const sequenced = new FileMounts(queue)
  const view = join(dir, 'view')
  await fs.link(source, view)
  const rebindView = jest.fn(relinking(source, view))
  await queue.run(view, () => sequenced.add(source, view, rebindView))
  rebindView.mockClear()
  let release!: () => void
  const mounting = queue.run(
    view,
    () =>
      new Promise<void>(resolve => {
        release = resolve
      }),
  )
  const writing = FileHelper.string(source).write({} as any, 'new')
  await new Promise(resolve => setTimeout(resolve, 20))
  expect(rebindView).not.toHaveBeenCalled()
  release()
  await Promise.all([mounting, writing])
  expect(rebindView).toHaveBeenCalledTimes(1)
  expect(await fs.readFile(view, 'utf8')).toBe('new')
  await sequenced.close()
})

test('a write does not remount a source whose mount another mount replaced', async () => {
  const view = join(dir, 'view')
  const other = join(dir, 'other')
  await fs.writeFile(other, 'other')
  await fs.link(source, view)
  let current = 'first'
  const refreshMount = jest.fn(
    async ({ attachment }: { attachment: string }) => {
      if (attachment !== current) return false
      await relink(source, view)
      return true
    },
  )
  const replaced = new FileMounts()
  try {
    await replaced.add(source, view, () =>
      refreshMount({ attachment: 'first' }),
    )
    refreshMount.mockClear()
    await relink(other, view)
    current = 'second'
    await FileHelper.string(source).write({} as any, 'new')
    expect(refreshMount).toHaveBeenCalledTimes(1)
    expect(await fs.readFile(view, 'utf8')).toBe('other')
    await FileHelper.string(source).write({} as any, 'newer')
    expect(refreshMount).toHaveBeenCalledTimes(1)
    expect(await fs.readFile(view, 'utf8')).toBe('other')
  } finally {
    await replaced.close()
  }
})
