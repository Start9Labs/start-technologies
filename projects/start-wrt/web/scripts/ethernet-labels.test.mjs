import assert from 'node:assert/strict'
import { test } from 'node:test'

import { portLabel } from '../src/app/routes/ethernet/labels.ts'

test('numbers the K1 LAN jacks in board order', () => {
  const board = { wan: ['eth1'], lan: ['eth0', 'eth2', 'eth3', 'eth4'] }
  assert.equal(portLabel('eth1', board), 'WAN')
  assert.equal(portLabel('eth0', board), 'LAN1')
  assert.equal(portLabel('eth4', board), 'LAN4')
  assert.equal(portLabel('usb_eth0', board), 'usb_eth0')
})

test('keeps the numbers in device-tree labels', () => {
  const board = { wan: ['sfp1', 'wan'], lan: ['lan3', 'lan2', 'lan0', 'sfp2'] }
  assert.equal(portLabel('wan', board), 'WAN')
  assert.equal(portLabel('lan0', board), 'LAN0')
  assert.equal(portLabel('lan3', board), 'LAN3')
  assert.equal(portLabel('sfp1', board), 'sfp1')
})

test('keeps board-listed VLAN and SFP interface names', () => {
  const board = { wan: ['sfp1'], lan: ['eth0.1', 'eth0.2'] }
  assert.equal(portLabel('sfp1', board), 'sfp1')
  assert.equal(portLabel('eth0.1', board), 'eth0.1')
  assert.equal(portLabel('eth0.2', board), 'eth0.2')
})
