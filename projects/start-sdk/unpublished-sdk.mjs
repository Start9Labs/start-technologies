#!/usr/bin/env node
// Runs a command whose npm resolves one locally built package tarball as if
// it were published, so a lockfile can pin an SDK version npm does not serve yet.
//
//   node unpublished-sdk.mjs <package.tgz> <command> [args...]
//
// Every other request redirects to the inherited registry. The served version
// carries no integrity and npmjs.org's tarball URL, which npm fetches through
// the configured registry: a lockfile pinning it is the one publication leaves valid.
import { execFileSync, spawn } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { createServer } from 'node:http'

const [tarball, command, ...args] = process.argv.slice(2)
if (!tarball || !command) {
  console.error('usage: unpublished-sdk.mjs <package.tgz> <command> [args...]')
  process.exit(2)
}

const manifest = JSON.parse(
  execFileSync('tar', ['-xzOf', tarball, 'package/package.json'], {
    encoding: 'utf8',
  }),
)
const bytes = readFileSync(tarball)
const upstream = (
  process.env.npm_config_registry || 'https://registry.npmjs.org/'
).replace(/\/?$/, '/')
const tarballPath = `/${manifest.name}/-/${manifest.name.split('/').pop()}-${manifest.version}.tgz`

const server = createServer(async (req, res) => {
  try {
    const path = decodeURIComponent(req.url.split('?')[0])
    if (req.method === 'GET' && path === `/${manifest.name}`) {
      const response = await fetch(`${upstream}${req.url.slice(1)}`, {
        headers: { accept: req.headers.accept ?? 'application/json' },
      })
      if (!response.ok && response.status !== 404)
        throw new Error(`${upstream} answered ${response.status}`)
      const document =
        response.status === 404
          ? { name: manifest.name, 'dist-tags': {}, versions: {} }
          : await response.json()
      document.versions[manifest.version] ??= {
        ...manifest,
        dist: { tarball: `https://registry.npmjs.org${tarballPath}` },
      }
      delete document.modified
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(JSON.stringify(document))
    } else if (req.method === 'GET' && path === tarballPath) {
      res.writeHead(200, { 'content-type': 'application/octet-stream' })
      res.end(bytes)
    } else {
      res.writeHead(307, { location: `${upstream}${req.url.slice(1)}` })
      res.end()
    }
  } catch (error) {
    res.writeHead(502)
    res.end(String(error))
  }
})

await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
const origin = `http://127.0.0.1:${server.address().port}`

const child = spawn(command, args, {
  stdio: 'inherit',
  env: { ...process.env, npm_config_registry: `${origin}/` },
})
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP'])
  process.on(signal, () => child.kill(signal))
child.on('error', error => {
  console.error(`unpublished-sdk: ${command}: ${error.message}`)
  process.exit(127)
})
child.on('exit', (code, signal) => {
  server.close()
  if (signal) process.kill(process.pid, signal)
  else process.exit(code ?? 1)
})
