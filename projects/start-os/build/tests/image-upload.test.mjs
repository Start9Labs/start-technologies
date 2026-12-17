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
  readdirSync,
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
    `${operation}\nreceive_os_image "$1" "$2" "$3" "$4" "$5"`,
    'fixture',
    volume,
    String(size),
    hash,
    tools,
    path.join(tools, 'upgrade'),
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

test('host uploader preserves raw bytes through an installed receiver without bootstrap effects', t => {
  const f = fixture(t)
  const image = path.join(f.directory, 'image with space.squashfs')
  const received = path.join(f.directory, 'received')
  writeFileSync(image, bytes)
  f.executable(f.bin, 'sudo', 'exec "$@"')
  f.executable(
    f.tools,
    'receive-os-image',
    'printf "%s\\n" "$@" > "$RECEIVER_ARGS"\n/bin/cat > "$RECEIVED"\nexit "${RECEIVER_STATUS:-0}"',
  )
  f.executable(f.bin, 'mktemp', 'exit 92')
  f.executable(
    f.bin,
    'ssh',
    'printf "%s\\n" "$@" > "$ARGS"\ncommand=${@: -1}\ncommand=${command//\\/usr\\/lib\\/startos\\/scripts\\/receive-os-image/$RECEIVER}\nexec sh -c "$command"',
  )
  const env = {
    ...f.env,
    RECEIVER: path.join(f.tools, 'receive-os-image'),
    RECEIVED: received,
    ARGS: path.join(f.directory, 'args'),
    RECEIVER_ARGS: path.join(f.directory, 'receiver-args'),
    SSHPASS: '',
  }
  const args = [path.join(root, 'scripts/upload-os-image.sh'), 'fixture', image]
  assert.equal(spawnSync('bash', args, { env }).status, 0)
  assert.deepEqual(readFileSync(received), bytes)
  assert.equal(
    readFileSync(env.RECEIVER_ARGS, 'utf8'),
    `${bytes.length}\n${checksum}\n`,
  )
  assert.match(readFileSync(env.ARGS, 'utf8'), /sudo bash -c/)
  assert.equal(
    spawnSync('bash', args, { env: { ...env, RECEIVER_STATUS: '76' } }).status,
    76,
  )
})

function bootstrapFixture(t) {
  const f = fixture(t)
  const checkout = path.join(f.directory, 'checkout')
  const localScripts = path.join(checkout, 'scripts')
  const helpers = path.join(checkout, 'projects/start-os/build/lib/scripts')
  const temporary = path.join(f.directory, 'bootstrap temporary')
  mkdirSync(localScripts, { recursive: true })
  mkdirSync(helpers, { recursive: true })
  mkdirSync(temporary)
  const uploader = path.join(localScripts, 'upload-os-image.sh')
  copyFileSync(path.join(root, 'scripts/upload-os-image.sh'), uploader)
  for (const name of [
    'receive-os-image',
    'os-image-store',
    'prune-boot',
    'os-image-lock-name',
    'os-image-lock-fd-name',
    'os-public-source-cache-name',
    'os-public-source-prune-name',
    'os-image-prune-name',
  ])
    copyFileSync(path.join(scripts, name), path.join(helpers, name))
  writeFileSync(
    path.join(helpers, 'receive-os-image'),
    receiver
      .replace('if [[ $UID -ne 0 ]]', 'if false')
      .replace('receive_os_image /media/startos', 'receive_os_image "$VOLUME"')
      .replace('/usr/lib/startos/scripts/upgrade', '"$UPDATER"'),
  )
  copyFileSync(
    path.join(f.tools, 'prune-boot'),
    path.join(helpers, 'prune-boot'),
  )
  f.executable(f.bin, 'sudo', 'exec "$@"')
  f.executable(
    f.bin,
    'ssh',
    `command=\${@: -1}
installed=/usr/lib/startos/scripts/receive-os-image
command=\${command//"$installed"/$INSTALLED_RECEIVER}
if [[ -n \${TRANSPORT:-} ]]; then exec sh -c "$command" < "$TRANSPORT"; fi
if [[ \${HOLD_TRANSPORT:-0} = 1 ]]; then
    { head -c 3; IFS= read -r gate < "$GATE"; /bin/cat; } | sh -c "$command"
    exit "$?"
fi
exec sh -c "$command"`,
  )
  f.executable(
    f.bin,
    'mktemp',
    `test "$1" = -d
test "$2" = /run/startos-image-upload.XXXXXX
directory=$(/usr/bin/mktemp -d "$TEMPORARY/startos-image-upload.XXXXXX")
stat -c '%a %u' "$directory" > "$DIRECTORY_MODE"
printf '%s' "$directory"`,
  )
  f.executable(
    f.bin,
    'chmod',
    `/bin/chmod "$@"
directory=$(dirname -- "$2")
find "$directory" -maxdepth 1 -type f -printf '%f %m\\n' | sort > "$HELPER_MODES"
cmp "$directory/os-image-store" "$EXPECTED_OWNER"
exit "\${BOOTSTRAP_STATUS:-0}"`,
  )
  const image = path.join(f.directory, 'image with space.squashfs')
  writeFileSync(image, bytes)
  const env = {
    ...f.env,
    SSHPASS: '',
    INSTALLED_RECEIVER: path.join(f.directory, 'absent-receiver'),
    UPDATER: path.join(f.tools, 'upgrade'),
    TEMPORARY: temporary,
    DIRECTORY_MODE: path.join(f.directory, 'directory-mode'),
    HELPER_MODES: path.join(f.directory, 'helper-modes'),
    EXPECTED_OWNER: path.join(scripts, 'os-image-store'),
  }
  const args = [uploader, 'fixture', image]
  return {
    ...f,
    helpers,
    temporary,
    env,
    uploadArgs: args,
    upload(extra = {}) {
      const result = spawnSync('bash', args, {
        env: { ...env, ...extra },
        encoding: 'utf8',
        timeout: 10000,
      })
      assert.equal(result.signal, null, result.stderr)
      assert.deepEqual(readdirSync(temporary), [])
      return result
    },
  }
}

test('released-server bootstrap uses private helpers and the guarded receiver through incoming upgrade', t => {
  const f = bootstrapFixture(t)
  writeFileSync(f.output, 'stale output')
  assert.equal(f.upload().status, 0)
  assert.deepEqual(readFileSync(f.output), bytes)
  assert.equal(
    readFileSync(f.events, 'utf8'),
    'admission\nboot\nextract\nupgrade\n',
  )
  assert.equal(
    readFileSync(f.env.DIRECTORY_MODE, 'utf8'),
    `700 ${process.getuid()}\n`,
  )
  assert.equal(
    readFileSync(f.env.HELPER_MODES, 'utf8'),
    'os-image-lock-fd-name 600\nos-image-lock-name 600\nos-image-prune-name 600\nos-image-store 600\nos-public-source-cache-name 600\nos-public-source-prune-name 600\nprune-boot 700\nreceive-os-image 700\n',
  )
  assert.equal(existsSync(f.env.INSTALLED_RECEIVER), false)
})

test('bootstrapped receiver rejects changed and truncated streams without publication', t => {
  for (const input of [bytes.subarray(0, 3), Buffer.alloc(bytes.length, 1)]) {
    const f = bootstrapFixture(t)
    const transport = path.join(f.directory, 'transport')
    writeFileSync(transport, input)
    const result = f.upload({ TRANSPORT: transport })
    assert.notEqual(result.status, 0)
    assert.match(result.stderr, /(?:size|checksum) mismatch/)
    assert.equal(existsSync(f.output), false)
    assert.equal(existsSync(f.partial), false)
    assert.equal(readFileSync(f.events, 'utf8'), 'admission\nboot\n')
  }
})

test('bootstrap failures clean private storage before receiving or changing images', t => {
  for (const stage of ['decode', 'permissions']) {
    const f = bootstrapFixture(t)
    writeFileSync(f.output, 'preserve before receiver')
    if (stage === 'decode')
      f.executable(f.bin, 'base64', '/bin/cat > /dev/null\nexit 72')
    const result = f.upload({ BOOTSTRAP_STATUS: '73' })
    assert.equal(result.status, stage === 'decode' ? 72 : 73)
    assert.equal(readFileSync(f.output, 'utf8'), 'preserve before receiver')
    assert.equal(existsSync(f.events), false)
  }
})

test('bootstrapped admission and incoming upgrade errors propagate with guarded retention', t => {
  for (const [extra, status, published] of [
    [{ FAIL_ADMISSION: '1' }, 74, false],
    [{ UPGRADE_STATUS: '77' }, 77, true],
  ]) {
    const f = bootstrapFixture(t)
    const rollback = path.join(f.volume, 'images/rollback.rootfs')
    writeFileSync(rollback, 'rollback')
    assert.equal(f.upload(extra).status, status)
    assert.equal(readFileSync(rollback, 'utf8'), 'rollback')
    assert.equal(existsSync(f.output), published)
    assert.equal(existsSync(f.partial), false)
  }
})

test('bootstrap does not bypass unsupported retained-cache ownership on an older server', t => {
  const f = bootstrapFixture(t)
  const cacheName = readFileSync(
    path.join(scripts, 'os-public-source-cache-name'),
    'utf8',
  ).trim()
  mkdirSync(path.join(f.volume, 'images', cacheName))
  const rollback = path.join(f.volume, 'images/rollback.rootfs')
  writeFileSync(rollback, 'rollback')
  f.executable(f.bin, 'startbox', 'echo unsupported-cache-owner >&2\nexit 69')
  const result = f.upload()
  assert.equal(result.status, 69)
  assert.match(result.stderr, /unsupported-cache-owner/)
  assert.equal(readFileSync(rollback, 'utf8'), 'rollback')
  assert.equal(existsSync(f.output), false)
  assert.equal(existsSync(f.events), false)
})

test('handled bootstrap interruption retires private helpers and partial bytes after lease exclusion', async t => {
  const f = bootstrapFixture(t)
  const gate = path.join(f.directory, 'gate')
  execFileSync('mkfifo', [gate])
  const child = spawn('bash', f.uploadArgs, {
    env: { ...f.env, HOLD_TRANSPORT: '1', GATE: gate },
    detached: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  const finished = once(child, 'close')
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null)
      process.kill(-child.pid, 'SIGKILL')
    await finished
  })
  const admitted = new Promise(resolve => {
    let output = ''
    child.stdout.on('data', chunk => {
      output += chunk
      if (output.includes('ready')) resolve()
    })
  })
  await Promise.race([
    admitted,
    finished.then(() => {
      throw new Error('bootstrap exited before admission')
    }),
  ])
  assert.equal(readdirSync(f.temporary).length, 1)
  const lock = path.join(f.volume, 'config', lockName)
  assert.equal(spawnSync('flock', ['--nonblock', lock, '-c', 'true']).status, 1)
  assert.equal(existsSync(f.output), false)
  process.kill(-child.pid, 'SIGTERM')
  const [status, signal] = await finished
  assert.ok(signal === 'SIGTERM' || (signal === null && status === 143))
  assert.equal(existsSync(f.partial), false)
  assert.deepEqual(readdirSync(f.temporary), [])
  assert.equal(spawnSync('flock', ['--nonblock', lock, '-c', 'true']).status, 0)
})
