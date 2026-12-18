import assert from 'node:assert/strict'
import test from 'node:test'

import { readWireGuardDraft } from '../src/app/routes/outbound/wireguard-config.ts'

const dualStack =
  '[Interface]\nAddress = 192.0.2.2/32, 2001:db8::2/128\n[Peer]\n'

test('split ranges cover both tunnel families', () => {
  const draft = readWireGuardDraft(
    `${dualStack}AllowedIPs = 128.0.0.0/1, ::0.0.0.0/1, 0.0.0.0/1, 8000::/1\n`,
  )
  assert.equal(draft.routingRestriction(), null)
})

test('a full IPv4 route still leaves a dual-stack tunnel restricted', () => {
  const restriction = readWireGuardDraft(
    `${dualStack}AllowedIPs = 0.0.0.0/0\n`,
  ).routingRestriction()
  const rewritten = restriction.routeAll()
  assert.equal(rewritten, `${dualStack}AllowedIPs = 0.0.0.0/0, ::/0\n`)
  assert.equal(readWireGuardDraft(rewritten).routingRestriction(), null)
})

test('route all inserts a missing AllowedIPs in the peer section', () => {
  const config =
    '[Interface]\r\nAddress = 2001:db8::2/128\r\n[Peer]\r\nEndpoint = vpn.example:51820\r\n'
  const restriction = readWireGuardDraft(config).routingRestriction()
  assert.deepEqual(restriction.allowedIps, [])
  const rewritten = restriction.routeAll()
  assert.equal(
    rewritten,
    '[Interface]\r\nAddress = 2001:db8::2/128\r\n[Peer]\r\nAllowedIPs = ::/0\r\nEndpoint = vpn.example:51820\r\n',
  )
  assert.equal(readWireGuardDraft(rewritten).routingRestriction(), null)
})

test('the warning and rewrite use the effective directives', () => {
  const config = [
    '[Interface]',
    'AllowedIPs = 0.0.0.0/0',
    'Address = 2001:db8::2/128',
    'Address = 192.0.2.2/32',
    'DNS = 192.0.2.53',
    'DNS = 203.0.113.53, vpn.example',
    '[Peer]',
    'AllowedIPs = 0.0.0.0/0',
    '  allowedIPS = 192.0.2.0/24',
    'Address = 2001:db8::2/128',
    '# AllowedIPs = 0.0.0.0/0, ::/0',
    '',
  ].join('\n')
  const draft = readWireGuardDraft(config)
  const restriction = draft.routingRestriction()
  assert.deepEqual(draft.dnsServers, ['203.0.113.53'])
  assert.deepEqual(restriction.allowedIps, ['192.0.2.0/24'])
  const rewritten = restriction.routeAll()
  assert.equal(
    rewritten,
    config.replace('  allowedIPS = 192.0.2.0/24', '  allowedIPS = 0.0.0.0/0'),
  )
  assert.equal(readWireGuardDraft(rewritten).routingRestriction(), null)
})
