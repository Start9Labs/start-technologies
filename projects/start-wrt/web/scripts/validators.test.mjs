import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { stripTypeScriptTypes } from 'node:module'
import test from 'node:test'

const source = await readFile(
  new URL('../src/app/utils/validators.ts', import.meta.url),
  'utf8',
)
const code = stripTypeScriptTypes(source, { mode: 'transform' })
const {
  CustomValidators,
  isValidIpv4,
  isValidIpv6,
  isValidIpNetwork,
  isValidIpv4Network,
} = await import(
  `data:text/javascript;base64,${Buffer.from(code).toString('base64')}`
)

const control = value => ({ value })

test('an IPv4 address is dotted decimal without leading zeros', () => {
  for (const ip of ['0.0.0.0', '1.1.1.1', '9.99.199.249', '255.255.255.255']) {
    assert.equal(isValidIpv4(ip), true, ip)
  }
  for (const ip of [
    '',
    '010.0.0.1',
    '00.0.0.0',
    '1.1.1',
    '1.1.1.256',
    '1.1.1.1.1',
    ' 1.1.1.1',
    '1.1.1.1\n',
    '+1.1.1.1',
  ]) {
    assert.equal(isValidIpv4(ip), false, JSON.stringify(ip))
  }
})

test('an IPv6 address is hex groups the router parses', () => {
  for (const ip of [
    '::',
    '::1',
    '1::',
    '2606:4700:4700::1111',
    '2001:0DB8:0000:0000:0000:0000:0000:0001',
    '1:2:3:4:5:6:7:8',
    '1:2:3:4:5:6:7::',
    '::2:3:4:5:6:7:8',
    '::ffff:102:304',
  ]) {
    assert.equal(isValidIpv6(ip), true, ip)
  }
  for (const ip of [
    '',
    ':',
    ':::',
    '1::2::3',
    '1:::2',
    ':1::',
    '1::2:',
    '1:2:3:4:5:6:7',
    '1:2:3:4:5:6:7:8:9',
    '1:2:3:4:5:6:7:8::',
    '12345::',
    'g::',
    '[::1]',
    'fe80::1%eth0',
    ' ::1',
    '1.2.3.4',
    '1.2.3.4::',
    '::ffff:1.2.3.4',
    '64:ff9b::8.8.8.8',
    '1:2:3:4:5:6:1.2.3.4',
    '::010.0.0.1',
  ]) {
    assert.equal(isValidIpv6(ip), false, JSON.stringify(ip))
  }
})

test('an IP network takes a decimal prefix length no wider than its family', () => {
  for (const value of [
    '1.2.3.4',
    '10.0.0.0/8',
    '::1',
    '::/0',
    '2001:db8::/32',
    '2001:db8::/032',
    '2001:db8::1/128',
  ]) {
    assert.equal(isValidIpNetwork(value), true, value)
  }
  for (const value of [
    '1.2.3.4/33',
    '2001:db8::/129',
    '2001:db8::/',
    '2001:db8::/32/1',
    '[2001:db8::1]',
    '::ffff:1.2.3.4',
    'example.com',
  ]) {
    assert.equal(isValidIpNetwork(value), false, JSON.stringify(value))
  }
})

test('an IPv4 network takes a decimal prefix length of 0 to 32', () => {
  for (const value of [
    '1.2.3.4',
    '0.0.0.0/0',
    '10.0.0.0/8',
    '10.0.0.0/08',
    '10.0.0.0/+8',
    '1.2.3.4/32',
  ]) {
    assert.equal(isValidIpv4Network(value), true, value)
  }
  for (const value of [
    '1.2.3.4/33',
    '1.2.3.4/',
    '1.2.3.4/8x',
    '1.2.3.4/ 8',
    '1.2.3.4/8/9',
    '010.0.0.0/8',
    '::1',
    'example.com',
  ]) {
    assert.equal(isValidIpv4Network(value), false, JSON.stringify(value))
  }
})

test('the form validators apply the same rules and pass an empty field', () => {
  assert.deepEqual(CustomValidators.ipv4()(control('010.0.0.1')), {
    ipv4: true,
  })
  assert.equal(CustomValidators.ipv4()(control('10.0.0.1')), null)
  assert.equal(CustomValidators.ipv4()(control('')), null)
  assert.deepEqual(CustomValidators.ipv4OrIpv6()(control('010.0.0.1')), {
    ip: true,
  })
  assert.equal(CustomValidators.ipv4OrIpv6()(control('2606:4700::1111')), null)
  assert.deepEqual(CustomValidators.ipv6()(control('1.2.3.4')), { ipv6: true })
  assert.deepEqual(CustomValidators.ipv4Network()(control('1.2.3.4/33')), {
    ipv4Network: true,
  })
  assert.equal(CustomValidators.ipv4Network()(control('10.0.0.0/8')), null)
  assert.equal(
    CustomValidators.ipList()(control('1.2.3.4, 10.0.0.0/8, 2001:db8::/32,')),
    null,
  )
  assert.deepEqual(CustomValidators.ipList()(control('1.2.3.4, 010.0.0.0/8')), {
    ipList: true,
  })
})
