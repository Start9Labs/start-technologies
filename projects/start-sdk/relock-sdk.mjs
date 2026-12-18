#!/usr/bin/env node
// Usage: node relock-sdk.mjs
// Records the published @start9labs/start-sdk in the package-lock.json of the
// service package in the working directory, once npm serves a version the lock
// pins without an integrity hash.
import { readFileSync, writeFileSync } from 'node:fs'
import {
  Failure,
  forgetSdk,
  isPublished,
  lockPath,
  requireSdkPin,
  run,
  runMain,
  sdkName,
  unhashedSdkPin,
  writeJson,
} from './sdk-pin.mjs'

// npm records the SDK's bundled dependencies only after extracting it.
const maxInstalls = 3

async function main() {
  const original = readFileSync(lockPath)
  const lock = JSON.parse(original)
  const pin = unhashedSdkPin(lock)
  if (!pin) {
    console.log(`${lockPath} pins no unpublished ${sdkName}.`)
    return
  }
  if (!isPublished(pin)) {
    console.log(`npm does not serve ${sdkName} ${pin} yet.`)
    return
  }
  forgetSdk(lock.packages)
  try {
    writeJson(lockPath, lock)
    for (let install = 0; install < maxInstalls; install++) {
      const before = readFileSync(lockPath, 'utf8')
      await run('npm', [
        'install',
        '--ignore-scripts',
        '--no-audit',
        '--no-fund',
      ])
      const after = readFileSync(lockPath, 'utf8')
      if (after === before) {
        if (!requireSdkPin(JSON.parse(after), pin).integrity)
          throw new Failure(
            `${lockPath} lacks integrity for published ${sdkName} ${pin}`,
          )
        return
      }
    }
    throw new Failure(`${lockPath} still changed after ${maxInstalls} installs`)
  } catch (error) {
    writeFileSync(lockPath, original)
    throw error
  }
}

await runMain(main)
