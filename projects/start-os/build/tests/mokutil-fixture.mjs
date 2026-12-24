import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import {
  mkdtempSync,
  readFileSync,
  writeFileSync,
  rmSync,
  mkdirSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

process.umask(0o077)
const vendor = '605dab50-e046-4300-abb6-3dd810dd8b23'
export const variable = (directory, name) =>
  join(directory, `${name}-${vendor}`)
export const oldHash = execFileSync('openssl', [
  'passwd',
  '-6',
  '-salt',
  'old',
  'fixture-old',
])
export const newHash = execFileSync('openssl', [
  'passwd',
  '-6',
  '-salt',
  'new',
  'fixture-new',
])

export function createCertificate(root, basename) {
  const certificate = join(root, `${basename}.der`)
  execFileSync(
    'openssl',
    [
      'req',
      '-new',
      '-x509',
      '-newkey',
      'rsa:2048',
      '-nodes',
      '-keyout',
      join(root, `${basename}.pem`),
      '-outform',
      'DER',
      '-out',
      certificate,
      '-subj',
      `/CN=${basename}`,
      '-set_serial',
      '1',
    ],
    { stdio: 'ignore' },
  )
  return certificate
}

export function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'mokutil-'))
  const efivars = join(root, 'efivars')
  mkdirSync(efivars)
  writeFileSync(
    join(efivars, 'SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c'),
    Buffer.from([7, 0, 0, 0, 0]),
  )
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const hashFile = join(root, 'password-hash')
  writeFileSync(hashFile, oldHash)
  const certificate = createCertificate(root, 'certificate')
  writeFileSync(join(root, 'new.hash'), newHash)
  const environment = (extraEnv = {}) => ({
    ...process.env,
    ...extraEnv,
    EFIVARFS_PATH: `${efivars}/`,
    LC_ALL: 'C',
    LD_PRELOAD: process.env.MOKUTIL_EFIVAR_FIXTURE,
  })
  const run = (args, binary = 'mokutil', input, extraEnv = {}) =>
    spawnSync(binary, args, {
      env: environment(extraEnv),
      encoding: 'utf8',
      timeout: 15000,
      input,
    })
  const imported = run([
    '--import',
    certificate,
    '--hash-file',
    hashFile,
    '--ignore-keyring',
  ])
  assert.equal(imported.status, 0, imported.stderr)
  return { root, efivars, hashFile, certificate, environment, run }
}

export function nativeRequest(f, args) {
  const request = variable(f.efivars, 'MokNew')
  const auth = variable(f.efivars, 'MokAuth')
  const originalRequest = readFileSync(request)
  const originalAuth = readFileSync(auth)
  rmSync(request)
  rmSync(auth)
  try {
    const result = f.run([
      ...args,
      '--hash-file',
      f.hashFile,
      '--ignore-keyring',
    ])
    assert.equal(result.status, 0, result.stderr)
    return readFileSync(request).subarray(4)
  } finally {
    writeFileSync(request, originalRequest)
    writeFileSync(auth, originalAuth)
  }
}

export function signatureList(native, entries, extraHeader = Buffer.alloc(0)) {
  const header = Buffer.from(native.subarray(0, 28))
  const payload = Buffer.concat(entries)
  assert.equal(payload.length % header.readUInt32LE(24), 0)
  header.writeUInt32LE(28 + extraHeader.length + payload.length, 16)
  header.writeUInt32LE(extraHeader.length, 20)
  return Buffer.concat([header, extraHeader, payload])
}
