import { closeSync, fstatSync, openSync, readSync } from 'node:fs'

const sectorSize = 512n
const emptyType = Buffer.alloc(16)

function readAt(fd, size, position) {
  const data = Buffer.alloc(size)
  if (readSync(fd, data, 0, size, Number(position)) !== size) {
    throw new Error('truncated GPT')
  }
  return data
}

function findPartition(path, base, name) {
  const fd = openSync(path, 'r')
  try {
    const header = readAt(fd, 92, base + sectorSize)
    if (header.toString('ascii', 0, 8) !== 'EFI PART') throw new Error('no GPT')
    const table = base + header.readBigUInt64LE(72) * sectorSize
    const count = header.readUInt32LE(80)
    const entrySize = header.readUInt32LE(84)
    const tableEnd = table + BigInt(count) * BigInt(entrySize)
    if (entrySize < 128 || tableEnd > BigInt(fstatSync(fd).size)) {
      throw new Error('invalid GPT entry array')
    }
    for (let i = 0; i < count; i++) {
      const entry = readAt(fd, 128, table + BigInt(i) * BigInt(entrySize))
      if (entry.subarray(0, 16).equals(emptyType)) continue
      if (entry.toString('utf16le', 56, 128).replace(/\0+$/, '') === name) {
        return {
          number: i + 1,
          offset: base + entry.readBigUInt64LE(32) * sectorSize,
        }
      }
    }
    throw new Error(`no ${name} partition`)
  } finally {
    closeSync(fd)
  }
}

const [path, base, name, field] = process.argv.slice(2)
try {
  console.log(String(findPartition(path, BigInt(base), name)[field]))
} catch (error) {
  console.error(`${path}: ${error.message}`)
  process.exitCode = 1
}
