import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { createPrivateKey, createPublicKey } from 'node:crypto'
import { writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { test } from 'node:test'
import { REPO } from './fixtures.mjs'
import { openpgpKey } from './openpgp-fixture.mjs'

const TOOL = join(REPO, 'projects/start-wrt/build/apk-key.mjs')

function apkKey(command, keyring, { input, passphrase } = {}) {
  const env = { ...process.env }
  delete env.STARTWRT_APK_KEY_PASSPHRASE
  if (passphrase !== undefined) env.STARTWRT_APK_KEY_PASSPHRASE = passphrase
  return spawnSync('node', [TOOL, command, keyring], {
    input,
    env,
    encoding: 'utf8',
  })
}

// The subkey's public key as GnuPG and OpenSSH write it, independent of apk-key.mjs.
function gnupgPem(key, print) {
  const path = join(key.env.GNUPGHOME, `${print}.pub`)
  writeFileSync(path, key.gpg('--export-ssh-key', `${print}!`))
  const ssh = spawnSync('ssh-keygen', ['-e', '-m', 'PKCS8', '-f', path], {
    encoding: 'utf8',
  })
  assert.equal(ssh.status, 0, ssh.stderr)
  return ssh.stdout
}

const publicHalf = pem =>
  createPublicKey(createPrivateKey(pem)).export({ type: 'spki', format: 'pem' })

test('the public key is the keyring P-521 signing subkey', t => {
  const key = openpgpKey(t)
  const print = key.addSigningSubkey()
  const expected = gnupgPem(key, print)
  for (const keyring of [key.keyring(), key.keyring(true)]) {
    const result = apkKey('public', keyring)
    assert.equal(result.status, 0, result.stderr)
    assert.equal(result.stdout, expected)
  }
})

test('a protected secret unlocks with its passphrase alone', t => {
  const key = openpgpKey(t, 'correct horse')
  const print = key.addSigningSubkey()
  const keyring = key.keyring()
  const input = key.gpg('--armor', '--export-secret-subkeys', `${print}!`)
  for (const [passphrase, error] of [
    [undefined, /set STARTWRT_APK_KEY_PASSPHRASE/],
    ['battery staple', /does not unlock the subkey/],
  ]) {
    const refused = apkKey('secret', keyring, { input, passphrase })
    assert.equal(refused.status, 1)
    assert.match(refused.stderr, error)
    assert.equal(refused.stdout, '')
  }
  const result = apkKey('secret', keyring, {
    input,
    passphrase: 'correct horse',
  })
  assert.equal(result.status, 0, result.stderr)
  assert.equal(publicHalf(result.stdout), gnupgPem(key, print))
})

test('an unprotected export of the whole key gives the signing subkey secret', t => {
  const key = openpgpKey(t)
  const print = key.addSigningSubkey()
  const result = apkKey('secret', key.keyring(), {
    input: key.gpg('--armor', '--export-secret-keys', key.primary),
  })
  assert.equal(result.status, 0, result.stderr)
  assert.equal(publicHalf(result.stdout), gnupgPem(key, print))
})

test('a revoked signing subkey gives way to its replacement', t => {
  const key = openpgpKey(t)
  const old = key.addSigningSubkey()
  const replacement = key.addSigningSubkey()
  const both = apkKey('public', key.keyring())
  assert.equal(both.status, 1)
  assert.match(both.stderr, /several P-521 signing subkeys/)
  key.revokeSubkey(old)
  const result = apkKey('public', key.keyring())
  assert.equal(result.status, 0, result.stderr)
  assert.equal(result.stdout, gnupgPem(key, replacement))
})

test('a keyring without a P-521 signing subkey is refused', t => {
  const key = openpgpKey(t)
  const result = apkKey('public', key.keyring())
  assert.equal(result.status, 1)
  assert.match(result.stderr, /no P-521 signing subkey/)
})
