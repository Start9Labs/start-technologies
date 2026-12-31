import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { readdirSync } from 'node:fs'
import { join } from 'node:path'
import { test } from 'node:test'
import { REPO } from './fixtures.mjs'
import { gpgHome } from './openpgp-fixture.mjs'

const APT = join(REPO, 'apt')

for (const name of readdirSync(APT).filter(name => name.endsWith('.gpg'))) {
  // GnuPG and apt read a `.gpg` keyring only as a binary export.
  test(`apt/${name} is a keyring GnuPG verifies with`, t => {
    const { env } = gpgHome(t)
    const result = spawnSync(
      'gpg',
      [
        '--no-options',
        '--batch',
        '--no-default-keyring',
        '--keyring',
        join(APT, name),
        '--with-colons',
        '--list-keys',
      ],
      { env, encoding: 'utf8' },
    )
    assert.equal(result.status, 0, result.stderr)
    assert.match(result.stdout, /^pub:/m, result.stderr)
  })
}
