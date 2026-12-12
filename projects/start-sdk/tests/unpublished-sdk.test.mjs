import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import test from 'node:test'

const overlay = resolve('unpublished-sdk.mjs')
const name = '@start9labs/start-sdk'
const tarballPath = '@start9labs/start-sdk/-/start-sdk-5.0.0.tgz'

async function withUpstream(t, published) {
  const server = createServer((req, res) => {
    if (decodeURIComponent(req.url) === `/${name}`) {
      res.end(
        JSON.stringify({
          name,
          'dist-tags': { latest: '4.1.0' },
          versions: Object.fromEntries(
            published.map(version => [
              version,
              { name, version, dist: { tarball: `${url}published.tgz` } },
            ]),
          ),
        }),
      )
    } else {
      res.end('upstream')
    }
  })
  await new Promise(done => server.listen(0, '127.0.0.1', done))
  const url = `http://127.0.0.1:${server.address().port}/`
  t.after(() => server.close())
  return url
}

function packTarball(t) {
  const directory = mkdtempSync(join(tmpdir(), 'sdk-unpublished-'))
  t.after(() => rmSync(directory, { recursive: true, force: true }))
  mkdirSync(join(directory, 'package'))
  writeFileSync(
    join(directory, 'package/package.json'),
    JSON.stringify({ name, version: '5.0.0', dependencies: { zod: '^4' } }),
  )
  execFileSync('tar', ['-czf', 'sdk.tgz', 'package'], { cwd: directory })
  return join(directory, 'sdk.tgz')
}

const probe = `
const registry = process.env.npm_config_registry
const download = await fetch(registry + '${tarballPath}')
const tarball = Buffer.from(await download.arrayBuffer()).toString('base64')
const packument = await (await fetch(registry + '@start9labs%2fstart-sdk')).json()
const other = await fetch(registry + 'zod', { redirect: 'manual' })
console.log(JSON.stringify({ packument, tarball, other: [other.status, other.headers.get('location')] }))
process.exitCode = 3
`

async function run(tarball, upstream, script = probe) {
  const child = spawn(
    process.execPath,
    [overlay, tarball, process.execPath, '--input-type=module', '-e', script],
    { env: { ...process.env, npm_config_registry: upstream } },
  )
  let stdout = ''
  child.stdout.on('data', chunk => (stdout += chunk))
  const [code, signal] = await once(child, 'close')
  return { code, signal, stdout }
}

test('an unpublished version joins the upstream packument and serves its tarball', async t => {
  const tarball = packTarball(t)
  const upstream = await withUpstream(t, ['4.1.0'])

  const { code, stdout } = await run(tarball, upstream)

  assert.equal(code, 3)
  const result = JSON.parse(stdout)
  assert.deepEqual(Object.keys(result.packument.versions), ['4.1.0', '5.0.0'])
  assert.equal(result.packument['dist-tags'].latest, '4.1.0')
  assert.deepEqual(result.packument.versions['5.0.0'].dist, {
    tarball: `https://registry.npmjs.org/${tarballPath}`,
  })
  assert.equal(result.packument.versions['5.0.0'].dependencies.zod, '^4')
  assert.equal(
    Buffer.from(result.tarball, 'base64').compare(readFileSync(tarball)),
    0,
  )
  assert.deepEqual(result.other, [307, `${upstream}zod`])
})

test('a published version keeps its upstream tarball even without a packument request', async t => {
  const tarball = packTarball(t)
  const upstream = await withUpstream(t, ['4.1.0', '5.0.0'])

  const { stdout } = await run(tarball, upstream)
  const result = JSON.parse(stdout)

  assert.equal(
    result.packument.versions['5.0.0'].dist.tarball,
    `${upstream}published.tgz`,
  )
  assert.equal(Buffer.from(result.tarball, 'base64').toString(), 'upstream')
})

test('the wrapper returns the command’s termination signal', async t => {
  const { code, signal } = await run(
    packTarball(t),
    undefined,
    'process.kill(process.pid, "SIGTERM")',
  )

  assert.equal(code, null)
  assert.equal(signal, 'SIGTERM')
})
