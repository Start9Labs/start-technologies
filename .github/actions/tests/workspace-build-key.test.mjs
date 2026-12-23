import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { test } from 'node:test'

const require = createRequire(import.meta.url)
const yaml = require('js-yaml')
const { generate } = require('../../../scripts/generate-forgejo-workflows.cjs')
const root = fileURLToPath(new URL('../../../', import.meta.url))
const generated = await generate(root)
const [, buildKeyFile] = readFileSync(
  join(root, 'shared-libs/crates/start-core/src/s9pk/init.rs'),
  'utf8',
).match(/pub const BUILD_KEY_FILE: &str = "([^"]+)";/)

const workflows = [
  ...['build', 'release'].map(name => {
    const file = `.github/workflows/${name}.yml`
    return [file, yaml.load(readFileSync(join(root, file), 'utf8'))]
  }),
  ...[...generated].map(([file, text]) => [file, yaml.load(text)]),
]

test("package CI provisions the workspace build key under start-core's name", () => {
  const steps = workflows.flatMap(([file, workflow]) =>
    Object.values(workflow.jobs || {})
      .flatMap(job => job.steps || [])
      .filter(step => step.name === 'Provision workspace build key')
      .map(step => [file, step.run]),
  )
  assert.ok(steps.length >= 8, `found ${steps.length} provisioning steps`)
  for (const [file, run] of steps) {
    assert.match(
      run,
      new RegExp(` \\.startos/${buildKeyFile.replaceAll('.', '\\.')}\\n`),
      file,
    )
  }
})
