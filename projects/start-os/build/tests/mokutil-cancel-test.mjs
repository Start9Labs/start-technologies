import assert from 'node:assert/strict'
import {
  readFileSync,
  writeFileSync,
  rmSync,
  mkdirSync,
  chmodSync,
  statSync,
} from 'node:fs'
import { join } from 'node:path'
import { test } from 'node:test'
import {
  fixture,
  variable,
  createCertificate,
  nativeRequest,
  signatureList,
} from './mokutil-fixture.mjs'

function mixedRequest(f) {
  const own = readFileSync(variable(f.efivars, 'MokNew')).subarray(4)
  const otherCertificate = createCertificate(f.root, 'alternative')
  const other = nativeRequest(f, ['--import', otherCertificate])
  assert.equal(own.readUInt32LE(24), other.readUInt32LE(24))
  const hash = nativeRequest(f, ['--import-hash', '11'.repeat(32)])
  const unknown = Buffer.from(hash)
  unknown.fill(0x47, 0, 16)
  const opaque = signatureList(
    unknown,
    [unknown.subarray(28)],
    Buffer.from([0, 255, 1, 0, 17]),
  )
  const header = Buffer.from([0, 128, 255])
  const group = signatureList(
    own,
    [other.subarray(28), own.subarray(28), other.subarray(28)],
    header,
  )
  const remaining = signatureList(
    own,
    [other.subarray(28), other.subarray(28)],
    header,
  )
  const attributes = Buffer.from([3, 0, 0, 0])
  const before = Buffer.concat([attributes, opaque, group, hash, own, opaque])
  const after = Buffer.concat([attributes, opaque, remaining, hash, opaque])
  writeFileSync(variable(f.efivars, 'MokNew'), before)
  return { before, after, otherCertificate, own, other, hash, opaque }
}

function cancel(f, certificate = f.certificate) {
  return f.run(['--cancel-import', certificate])
}

test('targeted cancellation retires its sole request without unenrolling or changing source keys', t => {
  const f = fixture(t)
  const request = variable(f.efivars, 'MokNew')
  const enrolled = variable(f.efivars, 'MokListRT')
  const deletion = variable(f.efivars, 'MokDel')
  const original = readFileSync(request)
  const key = readFileSync(join(f.root, 'certificate.pem'))
  const certificate = readFileSync(f.certificate)
  writeFileSync(enrolled, original)
  writeFileSync(deletion, Buffer.from('unrelated pending deletion'))
  const result = cancel(f)
  assert.equal(result.status, 0, result.stderr)
  assert.throws(() => readFileSync(request), { code: 'ENOENT' })
  assert.throws(() => readFileSync(variable(f.efivars, 'MokAuth')), {
    code: 'ENOENT',
  })
  assert.deepEqual(readFileSync(enrolled), original)
  assert.deepEqual(
    readFileSync(deletion),
    Buffer.from('unrelated pending deletion'),
  )
  assert.deepEqual(readFileSync(join(f.root, 'certificate.pem')), key)
  assert.deepEqual(readFileSync(f.certificate), certificate)
  assert.equal(cancel(f).status, 0)
})

test('targeted cancellation preserves opaque lists, headers, attributes, hashes and other certificate entries', t => {
  const f = fixture(t)
  const { after } = mixedRequest(f)
  const auth = readFileSync(variable(f.efivars, 'MokAuth'))
  const result = cancel(f)
  assert.equal(result.status, 0, result.stderr)
  assert.deepEqual(readFileSync(variable(f.efivars, 'MokNew')), after)
  assert.deepEqual(readFileSync(variable(f.efivars, 'MokAuth')), auth)
  assert.equal(cancel(f).status, 0)
  assert.deepEqual(readFileSync(variable(f.efivars, 'MokNew')), after)
})

test('native pending membership includes every certificate in a signature list', t => {
  const f = fixture(t)
  const { otherCertificate, own, other } = mixedRequest(f)
  writeFileSync(
    variable(f.efivars, 'MokNew'),
    Buffer.concat([
      Buffer.from([7, 0, 0, 0]),
      signatureList(own, [other.subarray(28), own.subarray(28)]),
    ]),
  )
  for (const certificate of [f.certificate, otherCertificate]) {
    const result = f.run(['--test-key', certificate, '--ignore-keyring'])
    assert.equal(result.status, 1, result.stderr)
    assert.equal(
      result.stdout.trim(),
      `${certificate} is already in the enrollment request`,
    )
  }
})

test('absent subjects and absent requests preserve shared authentication and original metadata', t => {
  const f = fixture(t)
  const certificate = createCertificate(f.root, 'absent')
  const request = variable(f.efivars, 'MokNew')
  const auth = variable(f.efivars, 'MokAuth')
  const bytes = readFileSync(request)
  const authentication = readFileSync(auth)
  const modified = statSync(request, { bigint: true }).mtimeNs
  assert.equal(cancel(f, certificate).status, 0)
  assert.deepEqual(readFileSync(request), bytes)
  assert.equal(statSync(request, { bigint: true }).mtimeNs, modified)
  assert.deepEqual(readFileSync(auth), authentication)
  rmSync(request)
  assert.equal(cancel(f).status, 0)
  assert.deepEqual(readFileSync(auth), authentication)
})

test('malformed signature framing rejects before any pending or authentication write', t => {
  const f = fixture(t)
  const request = variable(f.efivars, 'MokNew')
  const auth = readFileSync(variable(f.efivars, 'MokAuth'))
  const original = readFileSync(request)
  const mutations = [
    bytes => bytes.subarray(0, 4 + 27),
    bytes => {
      bytes.writeUInt32LE(0, 20)
      return bytes
    },
    bytes => {
      bytes.writeUInt32LE(0xffffffff, 20)
      return bytes
    },
    bytes => {
      bytes.writeUInt32LE(0xffffffff, 24)
      return bytes
    },
    bytes => {
      bytes.writeUInt32LE(0, 28)
      return bytes
    },
    bytes => {
      bytes.writeUInt32LE(16, 28)
      return bytes
    },
    bytes => {
      bytes.writeUInt32LE(bytes.readUInt32LE(28) - 1, 28)
      return bytes
    },
    bytes => Buffer.concat([bytes, Buffer.from([1])]),
  ]
  for (const mutate of mutations) {
    const malformed = mutate(Buffer.from(original))
    writeFileSync(request, malformed)
    const result = cancel(f)
    assert.notEqual(result.status, 0, result.stdout + result.stderr)
    assert.match(result.stderr, /Corrupted signature list/)
    assert.deepEqual(readFileSync(request), malformed)
    assert.deepEqual(readFileSync(variable(f.efivars, 'MokAuth')), auth)
  }
})

test('failed native cancellation rewrite preserves shared bytes and retries successfully', t => {
  const f = fixture(t)
  const { before, after } = mixedRequest(f)
  const request = variable(f.efivars, 'MokNew')
  const auth = readFileSync(variable(f.efivars, 'MokAuth'))
  chmodSync(request, 0o400)
  chmodSync(f.efivars, 0o500)
  try {
    const result = cancel(f)
    assert.notEqual(result.status, 0)
    assert.deepEqual(readFileSync(request), before)
    assert.deepEqual(readFileSync(variable(f.efivars, 'MokAuth')), auth)
  } finally {
    chmodSync(f.efivars, 0o700)
    chmodSync(request, 0o600)
  }
  const retry = cancel(f)
  assert.equal(retry.status, 0, retry.stderr)
  assert.deepEqual(readFileSync(request), after)
  assert.deepEqual(readFileSync(variable(f.efivars, 'MokAuth')), auth)
})

test('failed final request deletion is an error and retains the pending request', t => {
  const f = fixture(t)
  const request = variable(f.efivars, 'MokNew')
  const bytes = readFileSync(request)
  const auth = readFileSync(variable(f.efivars, 'MokAuth'))
  chmodSync(f.efivars, 0o500)
  try {
    assert.notEqual(cancel(f).status, 0)
    assert.deepEqual(readFileSync(request), bytes)
    assert.deepEqual(readFileSync(variable(f.efivars, 'MokAuth')), auth)
  } finally {
    chmodSync(f.efivars, 0o700)
  }
})

test('failed authentication retirement preserves requests for surgical, inverse and broad cancellation', t => {
  for (const command of ['--cancel-import', '--delete', '--revoke-import']) {
    const f = fixture(t)
    const request = variable(f.efivars, 'MokNew')
    const bytes = readFileSync(request)
    const auth = variable(f.efivars, 'MokAuth')
    rmSync(auth)
    mkdirSync(auth)
    const args =
      command === '--revoke-import' ? [command] : [command, f.certificate]
    const result = f.run(args)
    assert.notEqual(result.status, 0, command)
    assert.deepEqual(readFileSync(request), bytes, command)
    assert(statSync(auth).isDirectory())
    rmSync(auth, { recursive: true })
    assert.equal(f.run(args).status, 0, command)
    assert.throws(() => readFileSync(request), { code: 'ENOENT' })
  }
})

test('failed request retirement leaves no reset authentication and retries without losing enrolled keys', t => {
  for (const command of ['--cancel-import', '--delete', '--revoke-import']) {
    const f = fixture(t)
    const request = variable(f.efivars, 'MokNew')
    const auth = variable(f.efivars, 'MokAuth')
    const bytes = readFileSync(request)
    const enrolled = variable(f.efivars, 'MokListRT')
    const enrolledBytes = Buffer.concat([
      bytes.subarray(0, 4),
      nativeRequest(f, ['--import', createCertificate(f.root, 'enrolled')]),
    ])
    writeFileSync(enrolled, enrolledBytes)
    const args =
      command === '--revoke-import' ? [command] : [command, f.certificate]
    const result = f.run(args, 'mokutil', undefined, {
      MOKUTIL_FIXTURE_DENY_UNLINK: request,
    })
    assert.notEqual(result.status, 0, command)
    assert.deepEqual(readFileSync(request), bytes, command)
    assert.throws(() => readFileSync(auth), { code: 'ENOENT' })
    assert.deepEqual(readFileSync(enrolled), enrolledBytes)
    assert.equal(f.run(args).status, 0, command)
    assert.throws(() => readFileSync(request), { code: 'ENOENT' })
    assert.throws(() => readFileSync(auth), { code: 'ENOENT' })
    assert.deepEqual(readFileSync(enrolled), enrolledBytes)
  }
})

test('native inverse certificate requests share surgical multi-entry removal', t => {
  const f = fixture(t)
  const { after } = mixedRequest(f)
  const auth = readFileSync(variable(f.efivars, 'MokAuth'))
  const result = f.run([
    '--delete',
    f.certificate,
    '--hash-file',
    f.hashFile,
    '--ignore-keyring',
  ])
  assert.equal(result.status, 0, result.stderr)
  assert.deepEqual(readFileSync(variable(f.efivars, 'MokNew')), after)
  assert.deepEqual(readFileSync(variable(f.efivars, 'MokAuth')), auth)
  assert.throws(() => readFileSync(variable(f.efivars, 'MokDel')), {
    code: 'ENOENT',
  })
})

test('native inverse hash requests preserve surrounding opaque lists and signature headers', t => {
  const f = fixture(t)
  const first = nativeRequest(f, ['--import-hash', '11'.repeat(32)])
  const second = nativeRequest(f, ['--import-hash', '22'.repeat(32)])
  const unknown = Buffer.from(first)
  unknown.fill(0x48, 0, 16)
  const header = Buffer.from([0, 255, 3])
  const group = signatureList(
    first,
    [first.subarray(28), second.subarray(28)],
    header,
  )
  const remaining = signatureList(first, [second.subarray(28)], header)
  const attributes = Buffer.from([7, 0, 0, 0])
  writeFileSync(
    variable(f.efivars, 'MokNew'),
    Buffer.concat([attributes, unknown, group, unknown]),
  )
  writeFileSync(
    variable(f.efivars, 'MokListRT'),
    Buffer.concat([attributes, first]),
  )
  const result = f.run([
    '--delete-hash',
    '11'.repeat(32),
    '--hash-file',
    f.hashFile,
  ])
  assert.equal(result.status, 0, result.stderr)
  assert.deepEqual(
    readFileSync(variable(f.efivars, 'MokNew')),
    Buffer.concat([attributes, unknown, remaining, unknown]),
  )
})

test('native hash append preserves opaque and multi-certificate groups and native signature ownership', t => {
  const f = fixture(t)
  const { own, other, hash, opaque } = mixedRequest(f)
  const added = nativeRequest(f, ['--import-hash', '22'.repeat(32)])
  const header = Buffer.from([0, 255, 5])
  const group = signatureList(hash, [hash.subarray(28)], header)
  const merged = signatureList(
    hash,
    [hash.subarray(28), added.subarray(28)],
    header,
  )
  const certificates = signatureList(own, [
    own.subarray(28),
    other.subarray(28),
  ])
  const attributes = Buffer.from([7, 0, 0, 0])
  const request = variable(f.efivars, 'MokNew')
  writeFileSync(
    request,
    Buffer.concat([attributes, opaque, certificates, group, opaque]),
  )
  const result = f.run([
    '--import-hash',
    '22'.repeat(32),
    '--hash-file',
    f.hashFile,
  ])
  assert.equal(result.status, 0, result.stderr)
  assert.deepEqual(
    readFileSync(request),
    Buffer.concat([attributes, opaque, certificates, merged, opaque]),
  )
})

test('native hash import preserves a request containing only opaque signatures', t => {
  const f = fixture(t)
  const hash = nativeRequest(f, ['--import-hash', '11'.repeat(32)])
  const opaque = Buffer.from(hash)
  opaque.fill(0x49, 0, 16)
  const request = variable(f.efivars, 'MokNew')
  const attributes = Buffer.from([7, 0, 0, 0])
  writeFileSync(request, Buffer.concat([attributes, opaque]))
  const result = f.run([
    '--import-hash',
    '11'.repeat(32),
    '--hash-file',
    f.hashFile,
  ])
  assert.equal(result.status, 0, result.stderr)
  assert.deepEqual(
    readFileSync(request),
    Buffer.concat([attributes, hash, opaque]),
  )
})

test('invalid cancellation certificates and conflicting operations reject without mutation', t => {
  const f = fixture(t)
  const invalid = join(f.root, 'invalid.der')
  writeFileSync(invalid, 'not a certificate')
  const request = readFileSync(variable(f.efivars, 'MokNew'))
  const auth = readFileSync(variable(f.efivars, 'MokAuth'))
  for (const args of [
    ['--cancel-import', invalid],
    ['--cancel-import', join(f.root, 'missing.der')],
    ['--cancel-import', f.certificate, '--revoke-import'],
    ['--cancel-import', f.certificate, '--cancel-import', f.certificate],
  ]) {
    assert.notEqual(f.run(args).status, 0)
    assert.deepEqual(readFileSync(variable(f.efivars, 'MokNew')), request)
    assert.deepEqual(readFileSync(variable(f.efivars, 'MokAuth')), auth)
  }
})

test('native certificate mutations reject malformed forward and inverse request framing', t => {
  const f = fixture(t)
  const request = variable(f.efivars, 'MokNew')
  const malformed = Buffer.concat([readFileSync(request), Buffer.from([1])])
  const auth = readFileSync(variable(f.efivars, 'MokAuth'))
  const other = createCertificate(f.root, 'other')
  writeFileSync(request, malformed)
  for (const args of [
    ['--import', other],
    ['--delete', f.certificate],
  ]) {
    const result = f.run([
      ...args,
      '--hash-file',
      f.hashFile,
      '--ignore-keyring',
    ])
    assert.notEqual(result.status, 0, result.stdout + result.stderr)
    assert.deepEqual(readFileSync(request), malformed)
    assert.deepEqual(readFileSync(variable(f.efivars, 'MokAuth')), auth)
    assert.throws(() => readFileSync(variable(f.efivars, 'MokDel')), {
      code: 'ENOENT',
    })
  }
})

test('native inverse hash failures remain errors rather than completed removals', t => {
  const f = fixture(t)
  const hash = nativeRequest(f, ['--import-hash', '11'.repeat(32)])
  const attributes = Buffer.from([7, 0, 0, 0])
  const malformed = Buffer.concat([attributes, hash, Buffer.from([1])])
  const request = variable(f.efivars, 'MokNew')
  const auth = readFileSync(variable(f.efivars, 'MokAuth'))
  writeFileSync(request, malformed)
  writeFileSync(
    variable(f.efivars, 'MokListRT'),
    Buffer.concat([attributes, hash]),
  )
  const result = f.run([
    '--delete-hash',
    '11'.repeat(32),
    '--hash-file',
    f.hashFile,
  ])
  assert.notEqual(result.status, 0, result.stdout + result.stderr)
  assert.deepEqual(readFileSync(request), malformed)
  assert.deepEqual(readFileSync(variable(f.efivars, 'MokAuth')), auth)
})

test('native password input preserves a complete final line without a newline', t => {
  const f = fixture(t)
  const result = f.run(['--password'], 'mokutil', 'fixture-code\nfixture-code')
  assert.equal(result.status, 0, result.stdout + result.stderr)
  assert(readFileSync(variable(f.efivars, 'MokPW')).length > 4)
})
