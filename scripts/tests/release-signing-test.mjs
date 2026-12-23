import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { test } from 'node:test'
import { REPO } from './fixtures.mjs'
import { gpgHome, openpgpKey } from './openpgp-fixture.mjs'

function releaseShell(env, primary, script, ...args) {
  return spawnSync(
    'bash',
    [
      '-c',
      `source <(awk '/^SUBCOMMAND=/{exit} {print}' scripts/manage-release.sh)
REPO_ROOT="$PWD"
START9_GPG_KEY="$1"
shift
${script}`,
      'release-signing-test',
      primary,
      ...args,
    ],
    { cwd: REPO, env, encoding: 'utf8' },
  )
}

test('release assets stay signed only by the Start9 key when a configured signing subkey is present', t => {
  const key = openpgpKey(t)
  const subkey = key.addSigningSubkey()
  assert.ok(subkey)
  writeFileSync(join(key.env.GNUPGHOME, 'gpg.conf'), `local-user ${subkey}!\n`)
  const asset = join(key.env.GNUPGHOME, 'asset')
  writeFileSync(asset, 'asset')
  const signed = releaseShell(
    key.env,
    key.primary,
    'start9_signature "$1" "$1.asc"',
    asset,
  )
  assert.equal(signed.status, 0, signed.stderr)
  const status = String(
    key.gpg('--status-fd', '1', '--verify', `${asset}.asc`, asset),
  )
  const signers = Array.from(
    status.matchAll(/^\[GNUPG:\] VALIDSIG (\S+) /gm),
    ([, fingerprint]) => fingerprint,
  )
  assert.deepEqual(signers, [key.primary])
})

test('release pre-check requires the primary signing secret', t => {
  const key = openpgpKey(t)
  assert.ok(key.addSigningSubkey())
  const subkeyOnly = gpgHome(t)
  const imported = spawnSync('gpg', ['--batch', '--import'], {
    env: subkeyOnly.env,
    input: key.gpg('--export-secret-subkeys', key.primary),
    encoding: 'utf8',
  })
  assert.equal(imported.status, 0, imported.stderr)

  const preCheck = `
PROJECT=start-cli KIND=cli VERSION=0.0.0 TAG=start-cli/v0.0.0 NO_TRANSLATE=1
check_changelog_version() { :; }
detect_progress() { :; }
node() { :; }
gh() { :; }
sha256sum() { :; }
b3sum() { :; }
s3cmd() { :; }
cmd_pre_check`
  const available = releaseShell(key.env, key.primary, preCheck)
  assert.equal(available.status, 0, available.stderr)
  const missing = releaseShell(subkeyOnly.env, key.primary, preCheck)
  assert.equal(missing.status, 1, missing.stderr)
  assert.match(missing.stderr, /cannot sign release assets/)
})
