#!/usr/bin/env node
// Usage: node unpublished-sdk.mjs <package.tgz> <command> [args...]
// Runs the command with npm serving the tarball's version until npm publishes it.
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
const npmRegistry = 'https://registry.npmjs.org'
const upstream = (process.env.npm_config_registry || npmRegistry).replace(
  /\/?$/,
  '/',
)
const escapedName = manifest.name.replace('/', '%2f')
const tarballPath = `/${manifest.name}/-/${manifest.name.split('/').pop()}-${manifest.version}.tgz`

async function upstreamPackument(resource, accept = 'application/json') {
  const response = await fetch(`${upstream}${resource}`, {
    headers: { accept },
  })
  if (response.status === 404)
    return { name: manifest.name, 'dist-tags': {}, versions: {} }
  if (!response.ok) throw new Error(`${upstream} answered ${response.status}`)
  return response.json()
}

function redirect(res, location) {
  res.writeHead(307, { location })
  res.end()
}

const server = createServer(async (req, res) => {
  try {
    const resource = req.url.slice(1)
    const path = decodeURIComponent(req.url.split('?')[0])
    const requestsTarball = path === tarballPath
    if (
      req.method !== 'GET' ||
      (!requestsTarball && path !== `/${manifest.name}`)
    )
      return redirect(res, `${upstream}${resource}`)

    const document = await upstreamPackument(
      requestsTarball ? escapedName : resource,
      requestsTarball ? undefined : req.headers.accept,
    )
    const published = document.versions[manifest.version]
    if (requestsTarball) {
      if (published) return redirect(res, published.dist.tarball)
      res.writeHead(200, { 'content-type': 'application/octet-stream' })
      res.end(bytes)
      return
    }

    document.versions[manifest.version] ??= {
      ...manifest,
      // An unpublished SDK uses a portable URL without an integrity hash.
      dist: { tarball: `${npmRegistry}${tarballPath}` },
    }
    delete document.modified
    res.writeHead(200, { 'content-type': 'application/json' })
    res.end(JSON.stringify(document))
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
const forwardSignal = signal => child.kill(signal)
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP'])
  process.on(signal, forwardSignal)
child.on('error', error => {
  console.error(`unpublished-sdk: ${command}: ${error.message}`)
  process.exit(127)
})
child.on('exit', (code, signal) => {
  server.close()
  if (signal) {
    process.off(signal, forwardSignal)
    process.kill(process.pid, signal)
  } else {
    process.exit(code ?? 1)
  }
})
