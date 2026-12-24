import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import {
  closeSync,
  existsSync,
  mkdtempSync,
  openSync,
  readFileSync,
  watch,
  writeFileSync,
  writeSync,
} from 'node:fs'
import { join } from 'node:path'
import { test } from 'node:test'
import {
  createCertificate,
  fixture,
  nativeRequest,
  newHash,
  variable,
} from './mokutil-fixture.mjs'

function gatedCommand(t, f, args, operation, path) {
  const directory = mkdtempSync(join(f.root, 'gate-'))
  const release = join(directory, 'release')
  const ready = join(directory, 'ready')
  execFileSync('mkfifo', ['-m', '600', release])
  const releaseFd = openSync(release, 'r+')
  let notify
  const boundary = new Promise(resolve => {
    notify = resolve
  })
  const watcher = watch(directory, (_, name) => {
    if (String(name) === 'ready' && existsSync(ready)) notify()
  })
  const child = spawn('mokutil', args, {
    env: f.environment({
      MOKUTIL_FIXTURE_GATE_PATH: path,
      MOKUTIL_FIXTURE_GATE_OPERATION: operation,
      MOKUTIL_FIXTURE_GATE_DIRECTORY: directory,
    }),
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  let output = ''
  child.stdout.on('data', bytes => (output += bytes))
  child.stderr.on('data', bytes => (output += bytes))
  const exited = new Promise((resolve, reject) => {
    child.once('error', reject)
    child.once('exit', (code, signal) => resolve({ code, signal }))
  })
  t.after(async () => {
    watcher.close()
    if (child.exitCode === null && child.signalCode === null)
      child.kill('SIGKILL')
    await exited
    closeSync(releaseFd)
  })
  return {
    async wait() {
      await Promise.race([
        boundary,
        exited.then(result => {
          assert.fail(
            `native command exited before its mutation gate: ${JSON.stringify(result)} ${output}`,
          )
        }),
      ])
      assert.equal(child.exitCode, null)
      assert.equal(child.signalCode, null)
    },
    async kill() {
      assert(child.kill('SIGKILL'))
      assert.deepEqual(await exited, { code: null, signal: 'SIGKILL' })
    },
    async finish() {
      writeSync(releaseFd, Buffer.from([1]))
      assert.deepEqual(await exited, { code: 0, signal: null }, output)
    },
  }
}

const options = { timeout: 15000 }

test(
  'native interruption after authentication retirement leaves the request retryable',
  options,
  async t => {
    const f = fixture(t)
    const request = variable(f.efivars, 'MokNew')
    const auth = variable(f.efivars, 'MokAuth')
    const enrolled = variable(f.efivars, 'MokListRT')
    const before = readFileSync(request)
    writeFileSync(enrolled, before)
    const child = gatedCommand(
      t,
      f,
      ['--cancel-import', f.certificate],
      'unlink',
      auth,
    )
    await child.wait()
    assert.throws(() => readFileSync(auth), { code: 'ENOENT' })
    assert.deepEqual(readFileSync(request), before)
    await child.kill()
    assert.deepEqual(readFileSync(request), before)
    assert.equal(f.run(['--cancel-import', f.certificate]).status, 0)
    assert.throws(() => readFileSync(request), { code: 'ENOENT' })
    assert.throws(() => readFileSync(auth), { code: 'ENOENT' })
    assert.deepEqual(readFileSync(enrolled), before)
  },
)

test(
  'native interruption after surgical rewrite preserves unrelated requests on retry',
  options,
  async t => {
    const f = fixture(t)
    const request = variable(f.efivars, 'MokNew')
    const auth = variable(f.efivars, 'MokAuth')
    const own = readFileSync(request)
    const other = nativeRequest(f, [
      '--import',
      createCertificate(f.root, 'other'),
    ])
    writeFileSync(request, Buffer.concat([own, other]))
    const expected = Buffer.concat([own.subarray(0, 4), other])
    const authentication = readFileSync(auth)
    const child = gatedCommand(
      t,
      f,
      ['--cancel-import', f.certificate],
      'write',
      request,
    )
    await child.wait()
    assert.deepEqual(readFileSync(request), expected)
    assert.deepEqual(readFileSync(auth), authentication)
    await child.kill()
    assert.equal(f.run(['--cancel-import', f.certificate]).status, 0)
    assert.deepEqual(readFileSync(request), expected)
    assert.deepEqual(readFileSync(auth), authentication)
  },
)

test(
  'native interruption after authentication write keeps the new credential on retry',
  options,
  async t => {
    const f = fixture(t)
    const request = variable(f.efivars, 'MokNew')
    const auth = variable(f.efivars, 'MokAuth')
    const pending = readFileSync(request)
    const previous = readFileSync(auth)
    writeFileSync(f.hashFile, newHash)
    const args = ['--refresh-import-auth', '--hash-file', f.hashFile]
    const child = gatedCommand(t, f, args, 'write', auth)
    await child.wait()
    const committed = readFileSync(auth)
    assert.notDeepEqual(committed, previous)
    assert.deepEqual(readFileSync(request), pending)
    await child.kill()
    assert.equal(f.run(args).status, 0)
    assert.deepEqual(readFileSync(auth), committed)
    assert.deepEqual(readFileSync(request), pending)
    const expected = fixture(t)
    writeFileSync(expected.hashFile, newHash)
    assert.equal(
      expected.run(['--refresh-import-auth', '--hash-file', expected.hashFile])
        .status,
      0,
    )
    assert.deepEqual(
      readFileSync(variable(expected.efivars, 'MokAuth')),
      committed,
    )
  },
)

test(
  'native mutation gate releases only after the observed operation completes',
  options,
  async t => {
    const f = fixture(t)
    const request = variable(f.efivars, 'MokNew')
    const auth = variable(f.efivars, 'MokAuth')
    const before = readFileSync(request)
    const child = gatedCommand(
      t,
      f,
      ['--cancel-import', f.certificate],
      'unlink',
      auth,
    )
    await child.wait()
    assert.deepEqual(readFileSync(request), before)
    assert.throws(() => readFileSync(auth), { code: 'ENOENT' })
    await child.finish()
    assert.throws(() => readFileSync(request), { code: 'ENOENT' })
  },
)
