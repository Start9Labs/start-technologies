import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { test } from 'node:test'
import { REPO } from './fixtures.mjs'
import { openpgpKey } from './openpgp-fixture.mjs'

test('release assets stay signed by the Start9 key once it has a signing subkey', t => {
  const key = openpgpKey(t)
  key.addSigningSubkey()
  const asset = join(key.env.GNUPGHOME, 'asset')
  writeFileSync(asset, 'asset')
  const signed = spawnSync(
    'bash',
    [
      '-c',
      `source <(awk '/^SUBCOMMAND=/{exit} {print}' scripts/manage-release.sh)
START9_GPG_KEY=${key.primary}
start9_signature "$1" "$1.asc"`,
      'sign',
      asset,
    ],
    { cwd: REPO, env: key.env, encoding: 'utf8' },
  )
  assert.equal(signed.status, 0, signed.stderr)
  const status = String(
    key.gpg('--status-fd', '1', '--verify', `${asset}.asc`, asset),
  )
  assert.match(status, new RegExp(`VALIDSIG ${key.primary} `))
})
