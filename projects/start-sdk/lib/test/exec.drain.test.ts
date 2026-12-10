import * as cp from 'child_process'
import * as fs from 'fs/promises'
import { SubContainerEager } from '../util/SubContainer'
import { FileMounts } from '../util/fileMounts'

const realSpawn = jest.requireActual('child_process').spawn as typeof cp.spawn

jest.mock('child_process', () => ({
  ...jest.requireActual('child_process'),
  spawn: jest.fn(),
}))

jest.mock('fs/promises', () => ({
  ...jest.requireActual('fs/promises'),
  readFile: jest.fn(),
}))

const ROOTFS = '/tmp/does-not-exist'
const PROMPT_MS = 5000

// Runs the command in place of `start-container subcontainer exec`, which
// hands it the same descriptors.
beforeEach(() => {
  jest.mocked(fs.readFile).mockReset().mockResolvedValue('{}')
  jest
    .mocked(cp.spawn)
    .mockReset()
    .mockImplementation(((_: string, args: string[], options: object) => {
      const [program, ...rest] = args.slice(args.indexOf(ROOTFS) + 1)
      return realSpawn(program, rest, options)
    }) as any)
})

function subContainer() {
  const sub = Object.create(SubContainerEager.prototype)
  sub.imageId = 'test-image'
  sub.rootfs = ROOTFS
  sub.waitProc = async () => {}
  sub.fileMounts = new FileMounts()
  return sub as SubContainerEager<any>
}

const sh = (script: string, options = {}) =>
  subContainer().exec(['sh', '-c', script], { timeout: null, ...options })

async function timed<T>(promise: Promise<T>) {
  const start = Date.now()
  const value = await promise
  return { value, elapsed: Date.now() - start }
}

function backgroundPid(value: string) {
  const pid = Number(value.split('\n')[0])
  expect(Number.isSafeInteger(pid) && pid > 1).toBe(true)
  return pid
}

function terminated(pid: number) {
  try {
    process.kill(pid, 0)
    return false
  } catch {
    return true
  }
}

describe('SubContainerEager.exec at command exit', () => {
  test('returns while an idle background process holds the output', async () => {
    const { value, elapsed } = await timed(
      sh('sleep 30 & echo $! >&2; echo done'),
    )
    process.kill(backgroundPid(String(value.stderr)), 'SIGKILL')
    expect(elapsed).toBeLessThan(PROMPT_MS)
    expect(value).toMatchObject({ exitCode: 0, stdout: 'done\n' })
  })

  test('returns while a background process writes continuously', async () => {
    const { value, elapsed } = await timed(
      sh('yes & echo $! >&2; echo done; exit 3'),
    )
    expect(elapsed).toBeLessThan(PROMPT_MS)
    expect(value.exitCode).toBe(3)
    expect(String(value.stdout)).toContain('done\n')
    const pid = backgroundPid(String(value.stderr))
    for (let i = 0; i < 100 && !terminated(pid); i++)
      await new Promise(r => setTimeout(r, 50))
    expect(terminated(pid)).toBe(true)
  })

  test('keeps output beyond buffer capacity and the trailing bytes on both streams', async () => {
    const { value, elapsed } = await timed(
      sh(
        "head -c 300000 /dev/zero | tr '\\0' o; head -c 300000 /dev/zero | tr '\\0' e >&2; " +
          "head -c 60000 /dev/zero | tr '\\0' O; head -c 60000 /dev/zero | tr '\\0' E >&2; " +
          'sleep 30 & printf end; printf "END\n%s" "$!" >&2',
      ),
    )
    const [diagnostic, pid] = String(value.stderr).split('\n')
    process.kill(backgroundPid(pid), 'SIGKILL')
    expect(elapsed).toBeLessThan(PROMPT_MS)
    expect(value.stdout).toBe('o'.repeat(300000) + 'O'.repeat(60000) + 'end')
    expect(diagnostic).toBe('e'.repeat(300000) + 'E'.repeat(60000) + 'END')
  })

  test('keeps the exit status, signal and stdin', async () => {
    expect(await sh('exit 7')).toMatchObject({ exitCode: 7 })
    expect(await sh('kill -KILL $$')).toMatchObject({
      exitCode: null,
      exitSignal: 'SIGKILL',
    })
    expect(await sh('cat', { input: 'hello' })).toMatchObject({
      exitCode: 0,
      stdout: 'hello',
    })
  })
})
