import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import test from 'node:test'

const packer = resolve('pack.mjs')
const volumes = { sharedVolumes: true }
const smtp = { smtp: true }
const both = { ...volumes, ...smtp }
for (const [name, declared, packed, packStatus, inspectStatus, missing] of [
  ['skips archive inspection without opt-ins', {}, {}, 0, 0, null],
  ['keeps an archive with both opt-ins', both, both, 0, 0, null],
  ['rejects SMTP-only packages missing SMTP', smtp, {}, 0, 0, 'smtp'],
  ['rejects a missing SMTP opt-in', both, volumes, 0, 0, 'smtp'],
  ['rejects a missing volume opt-in', both, smtp, 0, 0, 'sharedVolumes'],
  ['rejects a false SMTP opt-in', smtp, { smtp: false }, 0, 0, 'smtp'],
  ['removes the output if packing fails', both, both, 1, 0, null],
  ['removes the output if inspection fails', both, both, 0, 1, null],
]) {
  test(name, t => {
    const succeeds = !packStatus && !inspectStatus && !missing
    const directory = mkdtempSync(join(tmpdir(), 'sdk-pack-'))
    t.after(() => rmSync(directory, { recursive: true, force: true }))
    mkdirSync(join(directory, 'javascript'))
    mkdirSync(join(directory, 'bin'))
    writeFileSync(
      join(directory, 'javascript/index.js'),
      `exports.manifest=${JSON.stringify(declared)}`,
    )
    writeFileSync(
      join(directory, 'bin/start-cli'),
      `#!${process.execPath}
const fs=require('node:fs')
const args=process.argv.slice(2)
fs.appendFileSync('calls',JSON.stringify(args)+'\\n')
if(args[1]==='pack') {
  fs.writeFileSync(args[args.indexOf('-o')+1],JSON.stringify(${JSON.stringify(packed)}))
  process.exit(${packStatus})
}
if(args[1]==='inspect') {
  if(${inspectStatus}) process.exit(${inspectStatus})
  process.stdout.write(fs.readFileSync(args[2]))
} else process.exit(1)
`,
      { mode: 0o755 },
    )
    const result = spawnSync(
      process.execPath,
      [packer, 'package.s9pk', '--arch=x86_64'],
      {
        cwd: directory,
        encoding: 'utf8',
        env: {
          ...process.env,
          PATH: `${join(directory, 'bin')}:${process.env.PATH}`,
        },
      },
    )
    assert.equal(result.status === 0, succeeds, result.stderr)
    assert.equal(existsSync(join(directory, 'package.s9pk')), succeeds)
    const calls = readFileSync(join(directory, 'calls'), 'utf8')
      .trim()
      .split('\n')
      .map(JSON.parse)
    assert.deepEqual(calls[0], [
      's9pk',
      'pack',
      '--arch=x86_64',
      '-o',
      'package.s9pk',
    ])
    const inspected = Object.keys(declared).length > 0 && packStatus === 0
    assert.equal(calls.length, inspected ? 2 : 1)
    if (inspected)
      assert.deepEqual(calls[1], [
        's9pk',
        'inspect',
        'package.s9pk',
        'cat',
        'manifest.json',
      ])
    if (missing)
      assert.match(result.stderr, new RegExp(`did not preserve ${missing}`))
  })
}
