import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import {
  readFileSync,
  writeFileSync,
  rmSync,
  mkdirSync,
  symlinkSync,
  copyFileSync,
} from 'node:fs'
import { createHash } from 'node:crypto'
import { join } from 'node:path'
import { test } from 'node:test'
import {
  fixture,
  variable,
  newHash,
  createCertificate,
  nativeRequest,
} from './mokutil-fixture.mjs'
import './mokutil-cancel-test.mjs'
import './mokutil-interrupt-test.mjs'

test('auth-only refresh preserves every pending byte and uses the native hash codec', t => {
  const f = fixture(t)
  const auth = variable(f.efivars, 'MokAuth')
  const request = variable(f.efivars, 'MokNew')
  const previousAuth = readFileSync(auth)
  const opaque = Buffer.concat([
    readFileSync(request),
    Buffer.from('opaque request tail'),
  ])
  writeFileSync(request, opaque)
  writeFileSync(f.hashFile, newHash)
  const result = f.run(['--refresh-import-auth', '--hash-file', f.hashFile])
  assert.equal(result.status, 0, result.stderr)
  assert.deepEqual(readFileSync(request), opaque)
  assert.notDeepEqual(readFileSync(auth), previousAuth)

  const expected = fixture(t)
  writeFileSync(expected.hashFile, newHash)
  rmSync(variable(expected.efivars, 'MokNew'))
  rmSync(variable(expected.efivars, 'MokAuth'))
  const imported = expected.run([
    '--import',
    expected.certificate,
    '--hash-file',
    expected.hashFile,
    '--ignore-keyring',
  ])
  assert.equal(imported.status, 0, imported.stderr)
  assert.deepEqual(
    readFileSync(auth),
    readFileSync(variable(expected.efivars, 'MokAuth')),
  )
  const retry = f.run(['--refresh-import-auth', '--hash-file', f.hashFile])
  assert.equal(retry.status, 0, retry.stderr)
  assert.deepEqual(readFileSync(request), opaque)
})

test('invalid authentication and absent/empty requests do not mutate firmware inputs', t => {
  const f = fixture(t)
  const auth = variable(f.efivars, 'MokAuth')
  const request = variable(f.efivars, 'MokNew')
  const previousAuth = readFileSync(auth)
  const previousRequest = readFileSync(request)
  writeFileSync(f.hashFile, 'not a password hash')
  assert.notEqual(
    f.run(['--refresh-import-auth', '--hash-file', f.hashFile]).status,
    0,
  )
  assert.deepEqual(readFileSync(auth), previousAuth)
  assert.deepEqual(readFileSync(request), previousRequest)
  writeFileSync(f.hashFile, newHash)
  rmSync(request)
  assert.notEqual(
    f.run(['--refresh-import-auth', '--hash-file', f.hashFile]).status,
    0,
  )
  assert.deepEqual(readFileSync(auth), previousAuth)
  writeFileSync(request, Buffer.from([7, 0, 0, 0]))
  assert.notEqual(
    f.run(['--refresh-import-auth', '--hash-file', f.hashFile]).status,
    0,
  )
  assert.deepEqual(readFileSync(auth), previousAuth)
})

test('absent imports leave absent and existing reset authentication unchanged', t => {
  const f = fixture(t)
  const auth = variable(f.efivars, 'MokAuth')
  const request = variable(f.efivars, 'MokNew')
  const previousAuth = readFileSync(auth)
  rmSync(request)
  rmSync(f.hashFile)
  for (const retainedReset of [true, false]) {
    if (!retainedReset) rmSync(auth)
    const result = f.run(['--refresh-import-auth', '--hash-file', f.hashFile])
    assert.equal(result.status, 1, result.stderr)
    assert.equal(result.stdout, '')
    assert.equal(result.stderr, '')
    assert.throws(() => readFileSync(request), { code: 'ENOENT' })
    if (retainedReset) assert.deepEqual(readFileSync(auth), previousAuth)
    else assert.throws(() => readFileSync(auth), { code: 'ENOENT' })
  }
})

test('unreadable and empty imports reject authentication handoff without mutation', t => {
  const f = fixture(t)
  const auth = variable(f.efivars, 'MokAuth')
  const request = variable(f.efivars, 'MokNew')
  const previousAuth = readFileSync(auth)
  rmSync(request)
  mkdirSync(request)
  writeFileSync(f.hashFile, newHash)
  const unreadable = f.run(['--refresh-import-auth', '--hash-file', f.hashFile])
  assert.equal(unreadable.status, 255, unreadable.stderr)
  assert.deepEqual(readFileSync(auth), previousAuth)
  rmSync(request, { recursive: true })
  const empty = Buffer.from([7, 0, 0, 0])
  writeFileSync(request, empty)
  assert.equal(
    f.run(['--refresh-import-auth', '--hash-file', f.hashFile]).status,
    255,
  )
  assert.deepEqual(readFileSync(request), empty)
  assert.deepEqual(readFileSync(auth), previousAuth)
})

test('withdrawal hands remaining imports to another credential without adding subjects', t => {
  const f = fixture(t)
  const request = variable(f.efivars, 'MokNew')
  const auth = variable(f.efivars, 'MokAuth')
  const enrolled = variable(f.efivars, 'MokListRT')
  const enrolledBytes = readFileSync(request)
  writeFileSync(enrolled, enrolledBytes)
  const other = createCertificate(f.root, 'remaining')
  const otherBytes = nativeRequest(f, ['--import', other])
  writeFileSync(request, Buffer.concat([enrolledBytes, otherBytes]))
  assert.equal(f.run(['--cancel-import', f.certificate]).status, 0)
  const remaining = readFileSync(request)
  assert.deepEqual(remaining.subarray(4), otherBytes)
  const previousAuth = readFileSync(auth)
  writeFileSync(f.hashFile, newHash)
  assert.equal(
    f.run(['--refresh-import-auth', '--hash-file', f.hashFile]).status,
    0,
  )
  assert.deepEqual(readFileSync(request), remaining)
  assert.notDeepEqual(readFileSync(auth), previousAuth)
  const expected = fixture(t)
  writeFileSync(expected.hashFile, newHash)
  assert.equal(
    expected.run(['--refresh-import-auth', '--hash-file', expected.hashFile])
      .status,
    0,
  )
  assert.deepEqual(
    readFileSync(auth),
    readFileSync(variable(expected.efivars, 'MokAuth')),
  )
  assert.equal(f.run(['--test-import', other]).status, 1)
  assert.deepEqual(readFileSync(enrolled), enrolledBytes)
  assert.equal(f.run(['--cancel-import', other]).status, 0)
  assert.equal(
    f.run(['--refresh-import-auth', '--hash-file', f.hashFile]).status,
    1,
  )
  assert.throws(() => readFileSync(request), { code: 'ENOENT' })
  assert.throws(() => readFileSync(auth), { code: 'ENOENT' })
  assert.deepEqual(readFileSync(enrolled), enrolledBytes)
})

test('failed native authentication writes preserve shared imports; stock cleanup loses them', t => {
  for (const binary of ['mokutil', '/unpatched-mokutil']) {
    const f = fixture(t)
    const request = variable(f.efivars, 'MokNew')
    const before = readFileSync(request)
    const auth = variable(f.efivars, 'MokAuth')
    rmSync(auth)
    mkdirSync(auth)
    const certificate = createCertificate(f.root, 'other')
    const result = f.run(
      ['--import', certificate, '--hash-file', f.hashFile, '--ignore-keyring'],
      binary,
    )
    assert.notEqual(result.status, 0)
    assert.match(result.stderr, /Failed to write MokAuth/)
    if (binary === 'mokutil') {
      const after = readFileSync(request)
      assert(after.length > before.length)
      assert.deepEqual(after.subarray(-before.length + 4), before.subarray(4))
      assert.notEqual(
        f.run(['--refresh-import-auth', '--hash-file', f.hashFile]).status,
        0,
      )
      assert.deepEqual(readFileSync(request), after)
    } else {
      assert.throws(() => readFileSync(request), { code: 'ENOENT' })
    }
  }
})

test('pending import observation is independent of enrolled and blocked certificate state', t => {
  const f = fixture(t)
  const request = variable(f.efivars, 'MokNew')
  const original = readFileSync(request)
  const auth = readFileSync(variable(f.efivars, 'MokAuth'))
  for (const name of ['MokListRT', 'MokListXRT']) {
    writeFileSync(variable(f.efivars, name), original)
    const result = f.run(['--test-import', f.certificate])
    assert.equal(result.status, 1, result.stderr)
    assert.equal(result.stdout, '')
    assert.equal(result.stderr, '')
  }
  rmSync(request)
  const absent = f.run(['--test-import', f.certificate])
  assert.equal(absent.status, 0, absent.stderr)
  assert.equal(absent.stdout, '')
  assert.equal(absent.stderr, '')
  assert.deepEqual(readFileSync(variable(f.efivars, 'MokAuth')), auth)
  assert.deepEqual(readFileSync(variable(f.efivars, 'MokListRT')), original)
})

test('pending import observation rejects unreadable and malformed inputs without mutation', t => {
  const f = fixture(t)
  const request = variable(f.efivars, 'MokNew')
  const original = readFileSync(request)
  const auth = readFileSync(variable(f.efivars, 'MokAuth'))
  const bad = join(f.root, 'invalid.der')
  writeFileSync(bad, 'not a certificate')
  for (const file of [bad, join(f.root, 'missing.der')]) {
    assert.equal(f.run(['--test-import', file]).status, 255)
    assert.deepEqual(readFileSync(request), original)
  }
  const broken = Buffer.concat([original, Buffer.from('broken tail')])
  writeFileSync(request, broken)
  assert.equal(f.run(['--test-import', f.certificate]).status, 255)
  assert.deepEqual(readFileSync(request), broken)
  rmSync(request)
  mkdirSync(request)
  assert.equal(f.run(['--test-import', f.certificate]).status, 255)
  assert.deepEqual(readFileSync(variable(f.efivars, 'MokAuth')), auth)
  for (const args of [
    ['--test-import', f.certificate, '--import', f.certificate],
    ['--test-import', f.certificate, '--test-import', f.certificate],
    ['--test-import', f.certificate, '--mokx'],
  ])
    assert.equal(f.run(args).status, 255)
})

const productionBinary = process.env.FDE_MOK_TEST_BINARY

test(
  'production native reserved subjects survive root changes and release abandoned requests',
  { skip: !productionBinary },
  t => {
    const f = fixture(t)
    const other = createCertificate(f.root, 'other')
    createCertificate(f.root, 'replacement')
    const original = readFileSync(variable(f.efivars, 'MokNew'))
    const modules = nativeRequest(f, ['--import', other])
    writeFileSync(variable(f.efivars, 'MokListRT'), original)
    writeFileSync(
      variable(f.efivars, 'MokNew'),
      Buffer.concat([original.subarray(0, 4), modules]),
    )
    const result = spawnSync(
      productionBinary,
      [
        '--exact',
        'fde::enrollment::tests::native_reserved_subjects_survive_root_changes_and_release_abandoned_requests',
        '--ignored',
        '--nocapture',
      ],
      {
        env: {
          ...process.env,
          FDE_MOK_NATIVE_ROOT: f.root,
          EFIVARFS_PATH: `${f.efivars}/`,
          LC_ALL: 'C',
          LD_PRELOAD: process.env.MOKUTIL_EFIVAR_FIXTURE,
        },
        encoding: 'utf8',
        timeout: 30000,
      },
    )
    assert.equal(result.status, 0, result.stdout + result.stderr)
    assert.match(result.stdout, /1 passed; 0 failed/)
  },
)
for (const [namespace, name] of [
  [
    'fde::enrollment::tests',
    'native_public_observation_keeps_pending_requests_and_authentication_unchanged',
  ],
  [
    'fde::enrollment::tests',
    'native_approval_instructions_require_current_successful_setup_authentication',
  ],
  ...[
    'native_completed_setup_requests_lost_keys_under_a_fresh_approval_code',
    'native_completed_setup_refreshes_a_preexisting_module_only_request',
    'native_application_pause_recovers_before_journal_with_current_credentials',
  ].map(name => ['fde::enrollment::pause::tests', name]),
  ...[
    'native_enrollment_recovery_repairs_console_and_withdrawal_before_reserving',
    'native_enrollment_recovery_requires_console_repair_but_not_an_unlocked_console',
  ].map(name => ['fde::enrollment::recovery_tests', name]),
  ...[
    'native_pending_refresh_preserves_subjects_and_changes_authentication',
    'native_unpatched_tool_rejects_before_request_mutation',
    'native_auth_failure_preserves_other_subjects_and_retry_finishes',
  ].map(name => ['util::mok::enrollment_tests', name]),
  ...[
    'native_setup_provenance_preserves_preexisting_subjects_across_reopen',
    'native_failed_setup_submission_keeps_introduced_subjects_owned',
    'native_managed_writes_invalidate_setup_provenance_before_firmware_mutation',
  ].map(name => ['util::mok::setup::tests', name]),
  ...[
    'native_withdrawal_reopens_exact_subjects_and_hands_off_current_authentication',
    'native_failed_withdrawal_retains_intent_and_retries_final_request_retirement',
    'native_failed_handoff_recovers_before_submission_with_the_latest_password',
    'native_reboot_and_unproved_requests_never_grant_withdrawal',
    'native_invalid_withdrawal_state_blocks_managed_mutation_and_preserves_reset',
  ].map(name => ['util::mok::withdrawal::tests', name]),
]) {
  test(`production ${name}`, { skip: !productionBinary }, t => {
    const f = fixture(t)
    const other = createCertificate(f.root, 'other')
    createCertificate(f.root, 'replacement')
    const env = {
      ...process.env,
      FDE_MOK_NATIVE_ROOT: f.root,
      EFIVARFS_PATH: `${f.efivars}/`,
      LC_ALL: 'C',
      LD_PRELOAD: process.env.MOKUTIL_EFIVAR_FIXTURE,
    }
    if (
      name ===
      'native_pending_refresh_preserves_subjects_and_changes_authentication'
    ) {
      const imported = f.run([
        '--import',
        other,
        '--hash-file',
        f.hashFile,
        '--ignore-keyring',
      ])
      assert.equal(imported.status, 0, imported.stderr)
    }
    if (name === 'native_unpatched_tool_rejects_before_request_mutation') {
      const bin = join(f.root, 'bin')
      mkdirSync(bin)
      symlinkSync('/unpatched-mokutil', join(bin, 'mokutil'))
      env.PATH = `${bin}:${process.env.PATH}`
    }
    const result = spawnSync(
      productionBinary,
      ['--exact', `${namespace}::${name}`, '--ignored', '--nocapture'],
      { env, encoding: 'utf8', timeout: 30000 },
    )
    assert.equal(result.status, 0, result.stdout + result.stderr)
    assert.match(result.stdout, /1 passed; 0 failed/)
  })
}

test('native installer resolves prior local revisions to the matching upstream source', t => {
  const f = fixture(t)
  const resources = join(f.root, 'resources')
  const bin = join(f.root, 'bin')
  mkdirSync(resources)
  mkdirSync(bin)
  copyFileSync('/mokutil-source/install', join(resources, 'install'))
  copyFileSync('/mokutil-revision', join(resources, 'revision'))
  writeFileSync(
    join(bin, 'dpkg-query'),
    '#!/bin/sh\nprintf "%s\\n" "$MOK_SOURCE_VERSION"\n',
    { mode: 0o755 },
  )
  writeFileSync(
    join(f.root, 'with-debian-source'),
    '#!/bin/sh\nprintf "%s\\n" "$@"\n',
    { mode: 0o755 },
  )
  for (const [version, expected] of [
    ['0.7.2-1+start9.1', '0.7.2-1'],
    ['0.7.2-1+deb13u1+start9.1', '0.7.2-1+deb13u1'],
    ['0.7.2-1', '0.7.2-1'],
  ]) {
    const args = execFileSync('bash', [join(resources, 'install')], {
      env: {
        ...process.env,
        PATH: `${bin}:${process.env.PATH}`,
        MOK_SOURCE_VERSION: version,
      },
      encoding: 'utf8',
    })
      .trim()
      .split('\n')
    assert.equal(args[0], 'mokutil')
    assert.equal(args[1], expected)
    assert.equal(args[3], resources)
    assert.equal(args[4], expected)
    assert.equal(args[5], readFileSync('/mokutil-revision', 'utf8').trim())
  }
})

test('source archive contains the actual patched native owner and package identity', () => {
  assert.deepEqual(
    execFileSync('dpkg-query', ['-W', '-f=${binary:Package}\\n']),
    readFileSync('/packages.before'),
  )
  execFileSync('diff', ['-r', '/apt-sources.before', '/etc/apt/sources.list.d'])
  assert(
    execFileSync('dpkg-query', ['-W', '-f=${Version}', 'mokutil'], {
      encoding: 'utf8',
    }).endsWith(readFileSync('/mokutil-revision', 'utf8').trim()),
  )
  const archive = '/usr/share/doc/mokutil/startos-source.tar.gz'
  const source = execFileSync('tar', ['-xOf', archive, './src/mokutil.c'], {
    encoding: 'utf8',
  })
  assert.match(source, /refresh_import_auth/)
  assert.match(source, /cancel_import/)
  assert.equal(
    execFileSync(
      'tar',
      ['-xOf', archive, './debian/startos-build/mokutil/revision'],
      { encoding: 'utf8' },
    ),
    readFileSync('/mokutil-revision', 'utf8'),
  )
  assert.match(
    execFileSync(
      'tar',
      ['-xOf', archive, './debian/startos-build/mokutil/build'],
      { encoding: 'utf8' },
    ),
    /dpkg-buildpackage --build=binary --no-sign --jobs=auto/,
  )
  const patch = execFileSync(
    'tar',
    ['-xOf', archive, './debian/patches/startos-shared-auth.patch'],
    { encoding: 'utf8' },
  )
  assert.match(patch, /GPL-3\.0-or-later/)
  assert.match(
    execFileSync('tar', ['-xOf', archive, './debian/rules'], {
      encoding: 'utf8',
    }),
    /dh/,
  )
  console.log(
    'Native mokutil SHA256:',
    createHash('sha256').update(readFileSync('/usr/bin/mokutil')).digest('hex'),
  )
})
