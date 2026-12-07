#!/usr/bin/env node
import { readFileSync, writeFileSync } from 'node:fs'
import { parseArgs } from 'node:util'
import {
  buildSdk,
  Failure,
  forgetSdk,
  isPublished,
  lockPath,
  overlayNpm,
  requireSdkPin,
  run,
  runMain,
  sdkFromTarball,
  sdkName,
  unhashedSdkPin,
  writeJson,
} from './sdk-pin.mjs'

const { values } = parseArgs({ options: { 'prebuilt-sdk': { type: 'string' } } })
const prebuiltSdk = values['prebuilt-sdk']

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
  forgetSdk(lock.packages)
  const published = isPublished(pin)
  const npm = published
    ? ['npm']
    : overlayNpm(
        prebuiltSdk ? sdkFromTarball(pin, prebuiltSdk) : await buildSdk(pin, {}),
      )
  try {
    writeJson(lockPath, lock)
    for (let install = 0; install < maxInstalls; install++) {
      const before = readFileSync(lockPath, 'utf8')
      await run(npm[0], [
        ...npm.slice(1),
        'install',
        '--ignore-scripts',
        '--no-audit',
        '--no-fund',
      ])
      const after = readFileSync(lockPath, 'utf8')
      if (after === before) {
        const entry = requireSdkPin(JSON.parse(after), pin)
        if (published && !entry.integrity)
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
