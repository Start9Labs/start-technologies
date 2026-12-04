import assert from 'node:assert/strict'
import { execFileSync, spawn, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import {
  copyFileSync,
  existsSync,
  linkSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../../../../', import.meta.url))
const scripts = path.join(root, 'projects/start-os/build/lib/scripts')
const receiver = readFileSync(path.join(scripts, 'receive-os-image'), 'utf8')
const operation = receiver.match(/^receive_os_image\(\) \([\s\S]*?^\)/m)?.[0]
assert.ok(operation)
const bytes = Buffer.from('native upload\0with bytes\n')
const checksum = execFileSync('b3sum', ['--no-names'], {
  input: bytes,
  encoding: 'utf8',
}).trim()
const lockName = readFileSync(
  path.join(scripts, 'os-image-lock-name'),
  'utf8',
).trim()

function fixture(t) {
  const directory = mkdtempSync(path.join(tmpdir(), 'startos-upload-'))
  t.after(() => rmSync(directory, { recursive: true, force: true }))
  const volume = path.join(directory, 'volume with space')
  const tools = path.join(directory, 'scripts')
  const bin = path.join(directory, 'bin')
  for (const dir of [
    volume,
    tools,
    bin,
    path.join(volume, 'images'),
    path.join(volume, 'config'),
  ])
    mkdirSync(dir)
  for (const name of [
    'os-image-store',
    'os-image-lock-name',
    'os-image-lock-fd-name',
    'os-public-source-cache-name',
  ])
    copyFileSync(path.join(scripts, name), path.join(tools, name))
  const current = path.join(volume, 'images', 'current.rootfs')
  writeFileSync(current, 'current')
  execFileSync('ln', [
    '-s',
    current,
    path.join(volume, 'config', 'current.rootfs'),
  ])
  const output = path.join(volume, 'images', 'next.rootfs')
  const partial = `${output}.partial`
  const events = path.join(directory, 'events')
  const executable = (where, name, body) =>
    writeFileSync(
      path.join(where, name),
      `#!/bin/bash\nset -euo pipefail\n${body}\n`,
      { mode: 0o755 },
    )
  const leased = `if flock --nonblock "$VOLUME/config/${lockName}" -c true; then exit 91; fi`
  executable(
    bin,
    'df',
    `test ! -e "$VOLUME/images/next.rootfs"\ntest ! -e "$VOLUME/images/next.rootfs.partial"\n${leased}\necho admission >> "$EVENTS"\ntest "\${FAIL_ADMISSION:-0}" = 0 || exit 74\nprintf 'Avail\\n999999999999\\n'`,
  )
  executable(
    tools,
    'prune-boot',
    `${leased}\necho boot >> "$EVENTS"\necho ready`,
  )
  executable(
    bin,
    'unsquashfs',
    `${leased}\ntest -f "$VOLUME/images/next.rootfs"\ntest ! -e "$VOLUME/images/next.rootfs.partial"\necho extract >> "$EVENTS"`,
  )
  executable(
    tools,
    'upgrade',
    `${leased}\ntest "$1" = "$VOLUME/images/next.rootfs"\ntest "$CHECKSUM" = "$EXPECTED_PREFIX"\ntest "$2" = "$CHECKSUM"\necho upgrade >> "$EVENTS"\nexit "\${UPGRADE_STATUS:-0}"`,
  )
  const env = {
    ...process.env,
    PATH: `${bin}:${process.env.PATH}`,
    VOLUME: volume,
    EVENTS: events,
    MARGIN: '0',
    EXPECTED_PREFIX: checksum.slice(0, 32),
  }
  const args = (size = bytes.length, hash = checksum) => [
    '-ec',
    `${operation}\nreceive_os_image "$1" "$2" "$3" "$4"`,
    'fixture',
    volume,
    String(size),
    hash,
    tools,
  ]
  return {
    directory,
    volume,
    tools,
    bin,
    current,
    output,
    partial,
    events,
    env,
    args,
    executable,
    run(input = bytes, size = bytes.length, hash = checksum, extra = {}) {
      const result = spawnSync('bash', args(size, hash), {
        input,
        encoding: 'utf8',
        env: { ...env, ...extra },
        timeout: 10000,
      })
      assert.equal(result.signal, null, result.stderr)
      return result
    },
  }
}

test('upload recovery precedes admission and one lease spans verified publication and upgrade', t => {
  const f = fixture(t)
  writeFileSync(f.output, 'stale invalid image')
  writeFileSync(f.partial, 'abandoned partial')
  assert.equal(f.run().status, 0)
  assert.deepEqual(readFileSync(f.output), bytes)
  assert.equal(existsSync(f.partial), false)
  assert.equal(
    readFileSync(f.events, 'utf8'),
    'admission\nboot\nextract\nupgrade\n',
  )
})

test('ordinary space admission recovers abandoned producer partials without touching other staging', t => {
  const f = fixture(t)
  const repackPartial = path.join(f.volume, 'images/next.squashfs.partial')
  const untouched = path.join(f.volume, 'images/.staging-owned')
  mkdirSync(untouched)
  writeFileSync(
    path.join(untouched, 'next.rootfs.partial'),
    'active nested input',
  )
  writeFileSync(path.join(f.volume, 'images/.download.tmp'), 'atomic input')
  writeFileSync(f.partial, 'abandoned upload')
  writeFileSync(repackPartial, 'abandoned repack')
  const result = spawnSync(
    'bash',
    [
      '-ec',
      'source "$1/os-image-store"; startos_prune_images "$2" 1 0',
      'prune',
      f.tools,
      f.volume,
    ],
    { env: f.env, encoding: 'utf8' },
  )
  assert.equal(result.status, 0, result.stderr)
  assert.equal(existsSync(f.partial), false)
  assert.equal(existsSync(repackPartial), false)
  assert.equal(
    readFileSync(path.join(untouched, 'next.rootfs.partial'), 'utf8'),
    'active nested input',
  )
  assert.equal(
    readFileSync(path.join(f.volume, 'images/.download.tmp'), 'utf8'),
    'atomic input',
  )
  assert.equal(readFileSync(f.events, 'utf8'), 'admission\n')
})

test('cross-producer partial recovery refuses selected aliases and directories before any deletion', t => {
  for (const kind of ['hardlink', 'directory']) {
    const f = fixture(t)
    const repackPartial = path.join(f.volume, 'images/next.squashfs.partial')
    writeFileSync(repackPartial, 'preserve both names')
    if (kind === 'hardlink') linkSync(f.current, f.partial)
    else mkdirSync(f.partial)
    const result = spawnSync(
      'bash',
      [
        '-ec',
        'source "$1/os-image-store"; startos_prune_images "$2" 1 0',
        'prune',
        f.tools,
        f.volume,
      ],
      { env: f.env, encoding: 'utf8' },
    )
    assert.notEqual(result.status, 0)
    assert.match(result.stderr, /Refusing to remove/)
    assert.equal(existsSync(f.partial), true)
    assert.equal(readFileSync(repackPartial, 'utf8'), 'preserve both names')
    assert.equal(readFileSync(f.current, 'utf8'), 'current')
    assert.equal(existsSync(f.events), false)
  }
})

test('truncated and oversized transport never publishes a listed image', t => {
  for (const input of [
    bytes.subarray(0, 3),
    Buffer.concat([bytes, Buffer.from('extra')]),
  ]) {
    const f = fixture(t)
    const result = f.run(input)
    assert.notEqual(result.status, 0)
    assert.match(result.stderr, /size mismatch/)
    assert.equal(existsSync(f.output), false)
    assert.equal(existsSync(f.partial), false)
    assert.equal(readFileSync(f.events, 'utf8'), 'admission\nboot\n')
  }
})

test('complete length does not permit changed image bytes', t => {
  const f = fixture(t)
  const changed = Buffer.from(bytes)
  changed[0] ^= 1
  const result = f.run(changed)
  assert.notEqual(result.status, 0)
  assert.match(result.stderr, /checksum mismatch/)
  assert.equal(existsSync(f.output), false)
  assert.equal(existsSync(f.partial), false)
})

test('failed input writer removes its partial without invoking upgrade', t => {
  const f = fixture(t)
  f.executable(f.bin, 'cat', '/bin/cat\nexit 75')
  assert.equal(f.run().status, 75)
  assert.equal(existsSync(f.output), false)
  assert.equal(existsSync(f.partial), false)
  assert.equal(readFileSync(f.events, 'utf8'), 'admission\nboot\n')
})

test('selected upload aliases reject recovery before removing either name', t => {
  for (const selected of ['output', 'partial']) {
    const f = fixture(t)
    writeFileSync(f.output, 'stale final')
    writeFileSync(f.partial, 'stale partial')
    rmSync(f[selected])
    linkSync(f.current, f[selected])
    assert.notEqual(f.run().status, 0)
    assert.equal(readFileSync(f[selected], 'utf8'), 'current')
    assert.equal(
      readFileSync(f[selected === 'output' ? 'partial' : 'output'], 'utf8'),
      selected === 'output' ? 'stale partial' : 'stale final',
    )
    assert.equal(existsSync(f.events), false)
  }
})

test('invalid transfer metadata rejects before recovery or admission', t => {
  const f = fixture(t)
  writeFileSync(f.output, 'preserved')
  for (const [size, hash] of [
    [0, checksum],
    ['1;false', checksum],
    [bytes.length, 'f'.repeat(32)],
  ])
    assert.equal(f.run(bytes, size, hash).status, 2)
  assert.equal(readFileSync(f.output, 'utf8'), 'preserved')
  assert.equal(existsSync(f.events), false)
})

test('admission failure recovers owned stale output without consuming stdin', t => {
  const f = fixture(t)
  writeFileSync(f.output, 'invalid')
  writeFileSync(f.partial, 'partial')
  const rollback = path.join(f.volume, 'images', 'rollback.rootfs')
  writeFileSync(rollback, 'rollback bytes')
  assert.equal(
    f.run(bytes, bytes.length, checksum, { FAIL_ADMISSION: '1' }).status,
    74,
  )
  assert.equal(readFileSync(rollback, 'utf8'), 'rollback bytes')
  assert.equal(existsSync(f.output), false)
  assert.equal(existsSync(f.partial), false)
  assert.equal(readFileSync(f.events, 'utf8'), 'admission\n')
})

test('malformed capacity output rejects before consuming rollback images', t => {
  const f = fixture(t)
  const rollback = path.join(f.volume, 'images', 'rollback.rootfs')
  writeFileSync(rollback, 'rollback bytes')
  f.executable(f.bin, 'df', "printf 'Avail\\nunknown\\n'")
  const result = f.run()
  assert.notEqual(result.status, 0)
  assert.match(result.stderr, /Cannot determine available image space/)
  assert.equal(readFileSync(rollback, 'utf8'), 'rollback bytes')
  assert.equal(existsSync(f.output), false)
})

test('upload holds the lease while input is incomplete and releases after handled interruption', async t => {
  const f = fixture(t)
  const child = spawn('bash', f.args(), {
    env: f.env,
    detached: true,
    stdio: ['pipe', 'pipe', 'pipe'],
  })
  const finished = once(child, 'close')
  const ready = Promise.race([
    once(child.stdout, 'data'),
    finished.then(() => {
      throw new Error('receiver exited before input admission')
    }),
  ])
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null)
      process.kill(-child.pid, 'SIGKILL')
    await finished
  })
  child.stdin.on('error', () => {})
  child.stdin.write(bytes.subarray(0, 3))
  await ready
  assert.equal(
    spawnSync('flock', [
      '--nonblock',
      path.join(f.volume, 'config', lockName),
      '-c',
      'true',
    ]).status,
    1,
  )
  assert.equal(existsSync(f.output), false)
  process.kill(-child.pid, 'SIGTERM')
  child.stdin.end()
  const [status, signal] = await finished
  assert.ok(signal === 'SIGTERM' || (signal === null && status === 143))
  assert.equal(existsSync(f.partial), false)
  assert.equal(
    spawnSync('flock', [
      '--nonblock',
      path.join(f.volume, 'config', lockName),
      '-c',
      'true',
    ]).status,
    0,
  )
})

test('upgrade errors propagate while the verified complete image remains readable', t => {
  const f = fixture(t)
  assert.equal(
    f.run(bytes, bytes.length, checksum, { UPGRADE_STATUS: '77' }).status,
    77,
  )
  assert.deepEqual(readFileSync(f.output), bytes)
  assert.equal(existsSync(f.partial), false)
})

test('local and GHA callers share a raw-stream uploader rather than independent prune and copy commands', () => {
  const makefile = readFileSync(
    path.join(root, 'projects/start-os/build.mk'),
    'utf8',
  )
  const recipe = makefile.match(
    /^start-os-update-squashfs:[\s\S]*?(?=^\S)/m,
  )?.[0]
  assert.match(recipe, /scripts\/upload-os-image\.sh/)
  assert.doesNotMatch(recipe, /call (?:cp|ssh)/)
  const gha = readFileSync(
    path.join(root, 'scripts/update-from-gha.sh'),
    'utf8',
  )
  assert.match(gha, /upload-os-image\.sh" "\$REMOTE" "\$SQUASHFS"/)
  assert.doesNotMatch(
    gha,
    /sudo tee|remote_sh.*(?:prune-images|prune-boot|scripts\/upgrade)/,
  )
})

test('host uploader preserves raw bytes and fails explicitly on an unsupported receiver', t => {
  const f = fixture(t)
  const image = path.join(f.directory, 'image with space.squashfs')
  const received = path.join(f.directory, 'received')
  writeFileSync(image, bytes)
  f.executable(f.bin, 'sudo', 'exec "$@"')
  f.executable(f.tools, 'receive-os-image', '/bin/cat > "$RECEIVED"')
  f.executable(
    f.bin,
    'ssh',
    'printf "%s\\n" "$@" > "$ARGS"\ncommand=${@: -1}\ncommand=${command//\\/usr\\/lib\\/startos\\/scripts\\/receive-os-image/$RECEIVER}\nexec bash -c "$command"',
  )
  const env = {
    ...f.env,
    RECEIVER: path.join(f.tools, 'receive-os-image'),
    RECEIVED: received,
    ARGS: path.join(f.directory, 'args'),
    SSHPASS: '',
  }
  const args = [path.join(root, 'scripts/upload-os-image.sh'), 'fixture', image]
  assert.equal(spawnSync('bash', args, { env }).status, 0)
  assert.deepEqual(readFileSync(received), bytes)
  assert.match(
    readFileSync(env.ARGS, 'utf8'),
    new RegExp(`receive-os-image ${bytes.length} ${checksum}`),
  )
  assert.match(readFileSync(env.ARGS, 'utf8'), /exit 69/)
  rmSync(received)
  rmSync(env.RECEIVER)
  assert.equal(spawnSync('bash', args, { env }).status, 69)
  assert.equal(existsSync(received), false)
})
