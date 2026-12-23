#!/usr/bin/env node
// Usage: apk-key.mjs public <keyring>
//          prints the keyring's P-521 signing subkey as the PEM public key apk trusts
//        apk-key.mjs secret <keyring> < <export>
//          prints that subkey's secret, read from `gpg --export-secret-subkeys`
//          output, as the PEM private key apk signs with
//        STARTWRT_APK_KEY_PASSPHRASE unlocks a passphrase-protected export.
//        Either input may be binary or ASCII-armored OpenPGP (RFC 4880, v4 keys).

import {
  createDecipheriv,
  createHash,
  createPrivateKey,
  createPublicKey,
} from 'node:crypto'
import { readFileSync, realpathSync } from 'node:fs'
import { pathToFileURL } from 'node:url'

const ECDSA = 19
const SECP521R1 = Buffer.from('2b81040023', 'hex')
const P521_BYTES = 66
const HASHES = {
  1: 'md5',
  2: 'sha1',
  8: 'sha256',
  9: 'sha384',
  10: 'sha512',
  11: 'sha224',
}
const CIPHERS = {
  7: { name: 'aes-128-cfb', keyLength: 16 },
  8: { name: 'aes-192-cfb', keyLength: 24 },
  9: { name: 'aes-256-cfb', keyLength: 32 },
}

function fail(message) {
  throw new Error(message)
}

export function dearmor(bytes) {
  const text = bytes.toString('latin1')
  const begin = text.indexOf('-----BEGIN PGP ')
  if (begin < 0) return bytes
  const lines = text.slice(begin).split(/\r?\n/)
  let at = 1
  while (at < lines.length && lines[at].trim() !== '') at++
  const body = []
  for (at++; at < lines.length; at++) {
    const line = lines[at].trim()
    if (line.startsWith('=') || line.startsWith('-----END')) break
    body.push(line)
  }
  return Buffer.from(body.join(''), 'base64')
}

function* packets(data) {
  let at = 0
  while (at < data.length) {
    const ctb = data[at++]
    if (!(ctb & 0x80)) fail('not an OpenPGP key')
    let tag
    let length
    if (ctb & 0x40) {
      tag = ctb & 0x3f
      const first = data[at++]
      if (first < 192) length = first
      else if (first < 224) length = ((first - 192) << 8) + data[at++] + 192
      else if (first === 255) {
        length = data.readUInt32BE(at)
        at += 4
      } else fail('a key packet has a partial length')
    } else {
      tag = (ctb >> 2) & 0x0f
      const lengthType = ctb & 3
      if (lengthType === 0) length = data[at++]
      else if (lengthType === 1) {
        length = data.readUInt16BE(at)
        at += 2
      } else if (lengthType === 2) {
        length = data.readUInt32BE(at)
        at += 4
      } else length = data.length - at
    }
    if (at + length > data.length) fail('a packet runs past the end of the key')
    yield { tag, body: data.subarray(at, at + length) }
    at += length
  }
}

function mpi(data, at) {
  const length = (data.readUInt16BE(at) + 7) >> 3
  return { value: data.subarray(at + 2, at + 2 + length), end: at + 2 + length }
}

// The public half of a v4 key packet; `end` is where a secret key's secret begins.
function keyMaterial(body) {
  if (body[0] !== 4) return { version: body[0] }
  const algorithm = body[5]
  if (algorithm !== ECDSA) return { version: 4, algorithm }
  const curveEnd = 7 + body[6]
  const point = mpi(body, curveEnd)
  return {
    version: 4,
    algorithm,
    curve: body.subarray(7, curveEnd),
    point: point.value,
    end: point.end,
  }
}

function fingerprint(body, end) {
  const length = Buffer.alloc(3)
  length[0] = 0x99
  length.writeUInt16BE(end, 1)
  return createHash('sha1')
    .update(length)
    .update(body.subarray(0, end))
    .digest('hex')
    .toUpperCase()
}

function isP521(key) {
  return key.algorithm === ECDSA && key.curve.equals(SECP521R1)
}

// A v4 signature's type and the key flags its hashed area states.
function signature(body) {
  if (body[0] !== 4) return null
  const hashed = body.subarray(6, 6 + body.readUInt16BE(4))
  let flags = 0
  for (let at = 0; at < hashed.length; ) {
    let length = hashed[at++]
    if (length >= 192 && length < 255)
      length = ((length - 192) << 8) + hashed[at++] + 192
    else if (length === 255) {
      length = hashed.readUInt32BE(at)
      at += 4
    }
    if ((hashed[at] & 0x7f) === 27) flags = hashed[at + 1] ?? 0
    at += length
  }
  return { type: body[1], flags }
}

// The keyring's one unrevoked P-521 subkey whose binding grants signing.
export function signingSubkey(keyring) {
  const subkeys = []
  let current = null
  for (const { tag, body } of packets(dearmor(keyring))) {
    if (tag === 14 || tag === 7) {
      current = { body, key: keyMaterial(body), sign: false, revoked: false }
      subkeys.push(current)
    } else if (tag === 2 && current) {
      const sig = signature(body)
      if (sig?.type === 0x28) current.revoked = true
      if (sig?.type === 0x18 && sig.flags & 0x02) current.sign = true
    } else if (tag === 5 || tag === 6 || tag === 13 || tag === 17) {
      current = null
    }
  }
  const signing = subkeys.filter(s => isP521(s.key) && s.sign && !s.revoked)
  if (signing.length === 0) fail('the keyring has no P-521 signing subkey')
  if (signing.length > 1) {
    const prints = signing.map(s => fingerprint(s.body, s.key.end)).join(', ')
    fail(`the keyring has several P-521 signing subkeys: ${prints}`)
  }
  return signing[0].key
}

function jwk(point, scalar) {
  if (point.length !== 1 + 2 * P521_BYTES || point[0] !== 4) {
    fail('the subkey is not an uncompressed P-521 point')
  }
  const key = {
    kty: 'EC',
    crv: 'P-521',
    x: point.subarray(1, 1 + P521_BYTES).toString('base64url'),
    y: point.subarray(1 + P521_BYTES).toString('base64url'),
  }
  if (scalar) {
    if (scalar.length > P521_BYTES) fail('the secret is not a P-521 scalar')
    key.d = Buffer.concat([
      Buffer.alloc(P521_BYTES - scalar.length),
      scalar,
    ]).toString('base64url')
  }
  return key
}

export function publicPem(key) {
  return createPublicKey({ key: jwk(key.point), format: 'jwk' }).export({
    type: 'spki',
    format: 'pem',
  })
}

// RFC 4880 3.7.1: hashes the salted passphrase, repeated to `count` octets.
function s2k(hash, keyLength, salt, passphrase, count) {
  const input = Buffer.concat([salt, Buffer.from(passphrase, 'utf8')])
  const total = Math.max(count, input.length)
  const chunk = Buffer.concat(
    Array(Math.max(1, Math.floor(65536 / input.length))).fill(input),
  )
  const parts = []
  for (let preload = 0; Buffer.concat(parts).length < keyLength; preload++) {
    const digest = createHash(hash).update(Buffer.alloc(preload))
    let left = total
    while (left > 0) {
      const take = Math.min(left, chunk.length)
      digest.update(chunk.subarray(0, take))
      left -= take
    }
    parts.push(digest.digest())
  }
  return Buffer.concat(parts).subarray(0, keyLength)
}

function checksum(data) {
  let sum = 0
  for (const byte of data) sum = (sum + byte) & 0xffff
  return sum
}

// The secret scalar of a v4 ECDSA secret-key packet.
function secretScalar(body, key, passphrase) {
  let at = key.end
  const usage = body[at++]
  let secret
  if (usage === 0) {
    secret = body.subarray(at)
    const scalar = mpi(secret, 0)
    if (
      checksum(secret.subarray(0, scalar.end)) !==
      secret.readUInt16BE(scalar.end)
    ) {
      fail('the subkey secret is corrupt')
    }
    return scalar.value
  }
  if (usage !== 254 && usage !== 255)
    fail(`the subkey secret uses unsupported protection ${usage}`)
  const cipher =
    CIPHERS[body[at++]] ?? fail('the subkey secret uses an unsupported cipher')
  const s2kType = body[at++]
  if (s2kType === 101)
    fail(
      'the export holds no secret for the subkey: it is a stub or on a smartcard',
    )
  const hash =
    HASHES[body[at++]] ?? fail('the subkey secret uses an unsupported hash')
  let salt = Buffer.alloc(0)
  let count = 0
  if (s2kType === 1 || s2kType === 3) {
    salt = body.subarray(at, at + 8)
    at += 8
  } else if (s2kType !== 0)
    fail(`the subkey secret uses unsupported S2K ${s2kType}`)
  if (s2kType === 3) {
    const coded = body[at++]
    count = (16 + (coded & 15)) << ((coded >> 4) + 6)
  }
  const iv = body.subarray(at, at + 16)
  at += 16
  if (passphrase === undefined) {
    fail('the export is passphrase-protected: set STARTWRT_APK_KEY_PASSPHRASE')
  }
  const decipher = createDecipheriv(
    cipher.name,
    s2k(hash, cipher.keyLength, salt, passphrase, count),
    iv,
  )
  secret = Buffer.concat([decipher.update(body.subarray(at)), decipher.final()])
  const scalar = mpi(secret, 0)
  const valid =
    usage === 254
      ? createHash('sha1')
          .update(secret.subarray(0, scalar.end))
          .digest()
          .equals(secret.subarray(scalar.end, scalar.end + 20))
      : checksum(secret.subarray(0, scalar.end)) ===
        secret.readUInt16BE(scalar.end)
  if (!valid) fail('STARTWRT_APK_KEY_PASSPHRASE does not unlock the subkey')
  return scalar.value
}

export function secretPem(exported, key, passphrase) {
  for (const { tag, body } of packets(dearmor(exported))) {
    if (tag !== 7) continue
    const candidate = keyMaterial(body)
    if (!isP521(candidate) || !candidate.point.equals(key.point)) continue
    const secret = createPrivateKey({
      key: jwk(key.point, secretScalar(body, candidate, passphrase)),
      format: 'jwk',
    })
    const derived = createPublicKey(secret).export({
      type: 'spki',
      format: 'der',
    })
    const expected = createPublicKey({
      key: jwk(key.point),
      format: 'jwk',
    }).export({
      type: 'spki',
      format: 'der',
    })
    if (!derived.equals(expected))
      fail('the subkey secret does not match its public key')
    return secret.export({ type: 'pkcs8', format: 'pem' })
  }
  fail('the export has no secret for the keyring P-521 signing subkey')
}

function main([command, keyring]) {
  if (!['public', 'secret'].includes(command) || !keyring) {
    fail('usage: apk-key.mjs public|secret <keyring>')
  }
  const key = signingSubkey(readFileSync(keyring))
  process.stdout.write(
    command === 'public'
      ? publicPem(key)
      : secretPem(
          readFileSync(0),
          key,
          process.env.STARTWRT_APK_KEY_PASSPHRASE,
        ),
  )
}

if (
  process.argv[1] &&
  import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href
) {
  try {
    main(process.argv.slice(2))
  } catch (e) {
    console.error(`ERROR: ${e.message}`)
    process.exit(1)
  }
}
