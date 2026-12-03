import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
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

async function withUpstream(t, published) {
  const requests = []
  const server = createServer((req, res) => {
    requests.push(req.url)
    if (decodeURIComponent(req.url) === `/${name}`) {
      res.end(
        JSON.stringify({
          name,
          'dist-tags': { latest: '4.1.0' },
          versions: Object.fromEntries(
            published.map(version => [
              version,
              { name, version, dist: { tarball: 'upstream' } },
            ]),
          ),
        }),
      )
    } else {
      res.end('upstream')
    }
  })
  await new Promise(done => server.listen(0, '127.0.0.1', done))
  t.after(() => server.close())
  return { url: `http://127.0.0.1:${server.address().port}/`, requests }
}

function packTarball(directory, version) {
  mkdirSync(join(directory, 'package'))
  writeFileSync(
    join(directory, 'package/package.json'),
    JSON.stringify({ name, version, dependencies: { zod: '^4' } }),
  )
  execFileSync('tar', ['-czf', 'sdk.tgz', 'package'], { cwd: directory })
  return join(directory, 'sdk.tgz')
}

const probe = `
const registry = process.env.npm_config_registry
const packument = await (await fetch(registry + '@start9labs%2fstart-sdk')).json()
const local = packument.versions['5.0.0']
const tarball = local?.dist.tarball.startsWith('http') ? Buffer.from(await (await fetch(registry + new URL(local.dist.tarball).pathname.slice(1))).arrayBuffer()).toString('base64') : null
const other = await fetch(registry + 'zod', { redirect: 'manual' })
console.log(JSON.stringify({ packument, tarball, other: [other.status, other.headers.get('location')] }))
process.exit(3)
`

function run(tarball, upstream) {
  return new Promise((done, fail) => {
    const child = spawn(
      process.execPath,
      [overlay, tarball, process.execPath, '--input-type=module', '-e', probe],
      { env: { ...process.env, npm_config_registry: upstream } },
    )
    let stdout = ''
    child.stdout.on('data', chunk => (stdout += chunk))
    child.on('error', fail)
    child.on('exit', code => done({ code, result: JSON.parse(stdout) }))
  })
}

test('an unpublished version joins the upstream packument and serves its tarball', async t => {
  const directory = mkdtempSync(join(tmpdir(), 'sdk-unpublished-'))
  t.after(() => rmSync(directory, { recursive: true, force: true }))
  const tarball = packTarball(directory, '5.0.0')
  const upstream = await withUpstream(t, ['4.1.0'])

  const { code, result } = await run(tarball, upstream.url)

  assert.equal(code, 3)
  assert.deepEqual(Object.keys(result.packument.versions), ['4.1.0', '5.0.0'])
  assert.equal(result.packument['dist-tags'].latest, '4.1.0')
  assert.deepEqual(result.packument.versions['5.0.0'].dist, {
    tarball: `https://registry.npmjs.org/${name}/-/start-sdk-5.0.0.tgz`,
  })
  assert.equal(result.packument.versions['5.0.0'].dependencies.zod, '^4')
  assert.equal(
    Buffer.from(result.tarball, 'base64').compare(readFileSync(tarball)),
    0,
  )
  assert.deepEqual(result.other, [307, `${upstream.url}zod`])
})

test('a published version keeps the upstream entry', async t => {
  const directory = mkdtempSync(join(tmpdir(), 'sdk-unpublished-'))
  t.after(() => rmSync(directory, { recursive: true, force: true }))
  const tarball = packTarball(directory, '5.0.0')
  const upstream = await withUpstream(t, ['4.1.0', '5.0.0'])

  const { result } = await run(tarball, upstream.url)

  assert.equal(result.packument.versions['5.0.0'].dist.tarball, 'upstream')
})
