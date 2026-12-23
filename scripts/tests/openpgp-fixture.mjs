import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

// A throwaway OpenPGP key shaped like Start9's apt keys: an Ed25519 primary with
// encryption subkeys, to which `addSigningSubkey` adds P-521 signing subkeys.
export function openpgpKey(t, passphrase = '') {
  // gpg-agent's socket path must stay short.
  const home = mkdtempSync(join(tmpdir(), 'gpg-'))
  const env = { ...process.env, GNUPGHOME: home }
  t.after(() => {
    spawnSync('gpgconf', ['--kill', 'all'], { env })
    rmSync(home, { recursive: true, force: true })
  })
  const gpg = (...args) => {
    const result = spawnSync(
      'gpg',
      [
        '--batch',
        '--quiet',
        '--pinentry-mode',
        'loopback',
        '--passphrase',
        passphrase,
        ...args,
      ],
      { env, maxBuffer: Infinity },
    )
    assert.equal(result.status, 0, String(result.stderr))
    return result.stdout
  }
  const fingerprints = record =>
    String(gpg('--with-colons', '--with-subkey-fingerprint', '--list-keys'))
      .split('\n')
      .reduce(
        ({ prints, next }, line) => {
          const fields = line.split(':')
          if (fields[0] === 'fpr' && next) prints.push(fields[9])
          return {
            prints,
            next: fields[0] === record && fields[11].includes('s'),
          }
        },
        { prints: [], next: false },
      ).prints

  gpg(
    '--quick-generate-key',
    'Test <test@example.invalid>',
    'ed25519',
    'sign,cert',
    'never',
  )
  const [primary] = fingerprints('pub')
  gpg('--quick-add-key', primary, 'cv25519', 'encr', 'never')
  gpg('--quick-add-key', primary, 'nistp521', 'encr', 'never')

  return {
    env,
    gpg,
    primary,
    // The fingerprint of a new P-521 signing subkey.
    addSigningSubkey() {
      const before = new Set(fingerprints('sub'))
      gpg('--quick-add-key', primary, 'nistp521/ecdsa', 'sign', 'never')
      return fingerprints('sub').find(print => !before.has(print))
    },
    revokeSubkey(print) {
      const index = String(
        gpg('--with-colons', '--with-subkey-fingerprint', '--list-keys'),
      )
        .split('\n')
        .filter(line => line.startsWith('fpr:'))
        .findIndex(line => line.split(':')[9] === print)
      const commands = join(home, 'revoke')
      writeFileSync(commands, `key ${index}\nrevkey\ny\n0\n\ny\nsave\n`)
      gpg('--command-file', commands, '--edit-key', primary)
    },
    // The public keyring, as `apt/*.gpg` holds it.
    keyring(armor = false) {
      const path = join(home, armor ? 'keyring.asc' : 'keyring.gpg')
      writeFileSync(
        path,
        gpg(...(armor ? ['--armor'] : []), '--export', primary),
      )
      return path
    },
  }
}
