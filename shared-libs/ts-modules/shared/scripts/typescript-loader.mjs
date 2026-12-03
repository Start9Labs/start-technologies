import assert from 'node:assert/strict'
import { existsSync, readFileSync } from 'node:fs'
import { createRequire, registerHooks } from 'node:module'
import { dirname } from 'node:path'
import { fileURLToPath } from 'node:url'
import linker from '@angular/compiler-cli/linker/babel'
import ts from 'typescript'

const { transformSync } = createRequire(
  import.meta.resolve('@angular/compiler-cli'),
)('@babel/core')

const configPath = fileURLToPath(
  new URL('../../../../tsconfig.json', import.meta.url),
)
const { config, error } = ts.readConfigFile(configPath, ts.sys.readFile)
assert.equal(error, undefined)
const compilerOptions = ts.convertCompilerOptionsFromJson(
  config.compilerOptions,
  dirname(configPath),
).options

registerHooks({
  resolve(specifier, context, next) {
    if (specifier.startsWith('.') && context.parentURL?.endsWith('.ts')) {
      const file = new URL(`${specifier}.ts`, context.parentURL)
      if (existsSync(file)) return { url: file.href, shortCircuit: true }
    }
    return next(specifier, context)
  },
  load(url, context, next) {
    // Links partially compiled libraries as the production build does.
    if (url.includes('/node_modules/') && url.endsWith('.mjs')) {
      const source = readFileSync(new URL(url), 'utf8')
      if (!source.includes('ɵɵngDeclare')) return next(url, context)
      return {
        format: 'module',
        source: transformSync(source, {
          filename: fileURLToPath(url),
          plugins: [linker],
          babelrc: false,
          configFile: false,
          compact: false,
        }).code,
        shortCircuit: true,
      }
    }
    if (!url.endsWith('.ts')) return next(url, context)
    return {
      format: 'module',
      source: ts.transpileModule(readFileSync(new URL(url), 'utf8'), {
        compilerOptions,
      }).outputText,
      shortCircuit: true,
    }
  },
})
