import { Injectable } from '@angular/core'
import { DiskInfo, pauseFor, StartOSDiskInfo } from '@start9labs/shared'
import {
  createRpcClient,
  createRpcStreamClient,
  RpcStreamOptions,
  RpcHandlers,
  T,
  tableTransport,
} from '@start9labs/start-core'
import { InstallOsParams, InstallOsRes } from '../types'
import { Api, ApiClient, ApiService, Params, Result } from './api.service'

@Injectable({
  providedIn: 'root',
})
export class MockApiService extends ApiService {
  private statusIndex = 0
  private installCompleted = false
  private readonly handlers: RpcHandlers<Api> = {
    'net.dns.status': async () => {
      if (this.statusIndex >= 2) return { bootstrap: false, gateway: null }
      return {
        bootstrap: true,
        gateway: {
          id: 'eth0',
          info: {
            name: null,
            secure: null,
            type: 'inbound-outbound',
            wireguardEndpointDomains: [],
            portMap: {
              pcp: { supported: null, at: null },
              natPmp: { supported: null, at: null },
              upnp: { supported: null, at: null },
              pcpHostname: { supported: null, at: null },
            },
            dnsUpdate: { supported: null, at: null },
            dns: {
              staticServers: null,
              servers: ['192.168.1.1:53'],
              source: 'gateway',
            },
            ipInfo: {
              name: 'Wired Connection 1',
              scopeId: 1,
              deviceType: 'ethernet',
              subnets: ['192.168.1.0/24'],
              wanIp: null,
              ntpServers: [],
              lanIp: ['192.168.1.2'],
              defaultRouteV4: 100,
              defaultRouteV6: null,
              dnsServers: ['192.168.1.1'],
            },
          },
        },
      }
    },
    'setup.status': () => this.setupStatus(),
    'setup.get-pubkey': async () => {
      await pauseFor(300)
      return {
        kty: 'EC',
        crv: 'P-256',
        x: 'yHTDYSfjU809fkSv9MmN4wuojf5c3cnD7ZDN13n-jz4',
        y: '8Mpkn744A5KDag0DmX2YivB63srjbugYZzWc3JOpQXI',
      }
    },
    'setup.set-keyboard': async params => {
      await pauseFor(300)
      return null
    },
    'setup.set-language': async params => {
      await pauseFor(300)
      return null
    },
    'setup.disk.list': async () => {
      await pauseFor(500)
      return MOCK_DISKS
    },
    'setup.install-os': async params => {
      await pauseFor(2000)
      this.installCompleted = true
      return {
        guid: params.dataDrive ? 'mock-data-guid' : null,
        osDrive: params.osDrive ?? null,
        attach: !!params.dataDrive && !params.dataDrive.wipe,
        mokEnrolled: true,
      }
    },
    'setup.cifs.verify': async params => {
      await pauseFor(1000)
      return {
        '9876-5432-1234-5678': {
          hostname: 'server-name',
          version: '0.4.0',
          formatStatus: 'legacy',
          timestamp: new Date().toISOString(),
        },
        '9876-5432-1234-5671': {
          hostname: 'server-name',
          version: '0.4.0',
          formatStatus: 'current',
          timestamp: new Date().toISOString(),
        },
      }
    },
    'setup.attach': async params => {
      await pauseFor(1000)
      this.statusIndex = 1
      return {
        progress: PROGRESS,
        guid: 'progress-guid',
      }
    },
    'setup.execute': async params => {
      await pauseFor(1000)
      this.statusIndex = 1
      return {
        progress: PROGRESS,
        guid: 'progress-guid',
      }
    },
    'setup.logs.follow': () => this.logFollow(),
    'setup.complete': async () => {
      await pauseFor(500)
      return {
        hostname: 'server-name',
        rootCa: ROOT_CA,
        needsRestart: this.installCompleted,
      }
    },
    'setup.exit': async () => {
      await pauseFor(500)
      return null
    },
    'setup.shutdown': async () => {
      await pauseFor(500)
      return null
    },
    'setup.restart': async () => {
      await pauseFor(500)
      return null
    },
  }
  readonly rpc = createRpcClient<ApiClient>(tableTransport<Api>(this.handlers))
  readonly streams: ApiService['streams'] = createRpcStreamClient<
    ApiService['streams']
  >({
    stream: async (method, _, options) => {
      switch (method) {
        case 'setup.status':
          return this.setupStatusStream(options)
        case 'setup.logs.follow':
          return this.logFollowStream(options)
        default:
          throw new Error(`No mock stream for ${method}`)
      }
    },
  })

  private async logFollow(signal?: AbortSignal) {
    await pauseFor(500, signal)
    return { startCursor: 'fakestartcursor', guid: 'logs-guid' }
  }

  private async logFollowStream(options?: RpcStreamOptions) {
    const initial = await this.logFollow(options?.signal)
    options?.signal?.throwIfAborted()
    return {
      initial: { ...initial, guid: null },
      items: this.logEntries(options?.signal),
    }
  }

  private async *logEntries(
    signal?: AbortSignal,
  ): AsyncGenerator<T.LogEntry, null> {
    while (true) {
      await pauseFor(500, signal)
      yield {
        timestamp: new Date().toISOString(),
        message: 'fake log entry',
        bootId: 'boot-id',
      }
    }
  }

  private async setupStatus(
    signal?: AbortSignal,
  ): Promise<Result<'setup.status'>> {
    await pauseFor(500, signal)
    this.statusIndex++
    if (this.statusIndex === 1) return { status: 'needs-install' }
    if (this.statusIndex > 3) {
      return {
        status: 'complete',
        hostname: 'server-name',
        rootCa: ROOT_CA,
        needsRestart: this.installCompleted,
      }
    }
    return { status: 'running', progress: PROGRESS, guid: 'progress-guid' }
  }

  private async setupStatusStream(options?: RpcStreamOptions) {
    const initial = await this.setupStatus(options?.signal)
    options?.signal?.throwIfAborted()
    return {
      initial:
        initial.status === 'running' ? { ...initial, guid: null } : initial,
      items:
        initial.status === 'running'
          ? this.setupProgress(options?.signal)
          : (async function* () {
              return null
            })(),
    }
  }

  private async *setupProgress(
    signal?: AbortSignal,
  ): AsyncGenerator<T.FullProgress, null> {
    await pauseFor(1000, signal)
    yield {
      overall: true,
      phases: [
        { name: 'Preparing Data', progress: true },
        { name: 'Transferring Data', progress: true },
        { name: 'Finalizing Setup', progress: true },
      ],
    }
    signal?.throwIfAborted()
    this.statusIndex = 4
    return null
  }

  async echo(params: Params<'echo'>, url: string): Promise<string> {
    if (url) {
      const num = Math.floor(Math.random() * 10) + 1
      if (num > 8) return params.message
      throw new Error()
    }
    await pauseFor(500)
    return params.message
  }
}

const GiB = 2 ** 30

const MOCK_DISKS: DiskInfo[] = [
  // 0 capacity - should be hidden entirely
  {
    logicalname: '/dev/sdd',
    stablePath: '/dev/disk/by-path/mock-sdd',
    partitionTable: null,
    vendor: 'Generic',
    model: 'Card Reader',
    partitions: [],
    capacity: 0,
    guid: null,
    filesystem: null,
  },
  // 10 GiB - too small for OS and data; also tests both vendor+model null
  {
    logicalname: '/dev/sde',
    stablePath: '/dev/disk/by-path/mock-sde',
    partitionTable: null,
    vendor: null,
    model: null,
    partitions: [
      {
        logicalname: '/dev/sde1',
        stablePath: '/dev/disk/by-path/mock-sde-part1',
        available: null,
        legacyBackup: false,
        label: null,
        capacity: 10 * GiB,
        used: null,
        startOs: {},
        guid: null,
        filesystem: null,
      },
    ],
    capacity: 10 * GiB,
    guid: null,
    filesystem: null,
  },
  // 18 GiB - exact OS boundary; tests vendor null with model present
  {
    logicalname: '/dev/sdf',
    stablePath: '/dev/disk/by-path/mock-sdf',
    partitionTable: null,
    vendor: null,
    model: 'SATA Flash Drive',
    partitions: [
      {
        logicalname: '/dev/sdf1',
        stablePath: '/dev/disk/by-path/mock-sdf-part1',
        available: null,
        legacyBackup: false,
        label: null,
        capacity: 18 * GiB,
        used: null,
        startOs: {},
        guid: null,
        filesystem: null,
      },
    ],
    capacity: 18 * GiB,
    guid: null,
    filesystem: null,
  },
  // 20 GiB - exact data boundary; tests vendor present with model null
  {
    logicalname: '/dev/sdg',
    stablePath: '/dev/disk/by-path/mock-sdg',
    partitionTable: null,
    vendor: 'PNY',
    model: null,
    partitions: [
      {
        logicalname: '/dev/sdg1',
        stablePath: '/dev/disk/by-path/mock-sdg-part1',
        available: null,
        legacyBackup: false,
        label: null,
        capacity: 20 * GiB,
        used: null,
        startOs: {},
        guid: null,
        filesystem: null,
      },
    ],
    capacity: 20 * GiB,
    guid: null,
    filesystem: null,
  },
  // 30 GiB - OK for OS or data alone, too small for both (< 38 GiB)
  {
    logicalname: '/dev/sdh',
    stablePath: '/dev/disk/by-path/mock-sdh',
    partitionTable: null,
    vendor: 'SanDisk',
    model: 'Ultra',
    partitions: [
      {
        logicalname: '/dev/sdh1',
        stablePath: '/dev/disk/by-path/mock-sdh-part1',
        available: null,
        legacyBackup: false,
        label: null,
        capacity: 30 * GiB,
        used: null,
        startOs: {},
        guid: null,
        filesystem: null,
      },
    ],
    capacity: 30 * GiB,
    guid: null,
    filesystem: null,
  },
  // 30 GiB, whole-disk StartOS pool (ext4) - preserve/overwrite dialog with the
  // ext4 conversion warning; preserve is blocked if the OS drive is this drive
  {
    logicalname: '/dev/sdi',
    stablePath: '/dev/disk/by-path/mock-sdi',
    partitionTable: null,
    vendor: 'Kingston',
    model: 'A400',
    partitions: [
      {
        logicalname: '/dev/sdi1',
        stablePath: '/dev/disk/by-path/mock-sdi-part1',
        available: null,
        legacyBackup: false,
        label: null,
        capacity: 30 * GiB,
        used: null,
        startOs: {
          'small-server-id': {
            hostname: 'small-server',
            version: '0.4.0',
            formatStatus: 'unknown',
            timestamp: new Date().toISOString(),
          },
        },
        guid: null,
        filesystem: null,
      },
    ],
    capacity: 30 * GiB,
    guid: 'STARTOS_SMALLPOOL00000000000000000000000000000000000000000000',
    filesystem: 'ext2',
  },
  // 500 GB - large, always OK
  {
    logicalname: '/dev/sda',
    stablePath: '/dev/disk/by-path/mock-sda',
    partitionTable: null,
    vendor: 'Samsung',
    model: 'SSD 970 EVO Plus',
    partitions: [
      {
        logicalname: '/dev/sda1',
        stablePath: '/dev/disk/by-path/mock-sda-part1',
        available: null,
        legacyBackup: false,
        label: null,
        capacity: 500000000000,
        used: null,
        startOs: {},
        guid: null,
        filesystem: null,
      },
    ],
    capacity: 500000000000,
    guid: null,
    filesystem: null,
  },
  // 1 TB, StartOS pool on a partition (0.3.x single-drive layout) - preserve
  // requires selecting this drive for the OS too
  {
    logicalname: '/dev/sdb',
    stablePath: '/dev/disk/by-path/mock-sdb',
    partitionTable: null,
    vendor: 'Crucial',
    model: 'MX500',
    partitions: [
      {
        logicalname: '/dev/sdb1',
        stablePath: '/dev/disk/by-path/mock-sdb-part1',
        available: null,
        legacyBackup: false,
        label: null,
        capacity: 1000000000000,
        used: null,
        startOs: {
          '1234-5678-9876-5432': {
            hostname: 'existing-server',
            version: '0.4.0',
            formatStatus: 'unknown',
            timestamp: new Date().toISOString(),
          },
        },
        guid: 'EMBASSY_BIGPOOL000000000000000000000000000000000000000000000',
        filesystem: 'btrfs',
      },
    ],
    capacity: 1000000000000,
    guid: null,
    filesystem: null,
  },
  // 2 TB, foreign (non-StartOS) LVM pool - the preserve/overwrite dialog opens
  // with preserve disabled: no StartOS data to preserve
  {
    logicalname: '/dev/sdc',
    stablePath: '/dev/disk/by-path/mock-sdc',
    partitionTable: null,
    vendor: 'WD',
    model: 'Blue SN570',
    partitions: [
      {
        logicalname: '/dev/sdc1',
        stablePath: '/dev/disk/by-path/mock-sdc-part1',
        available: 1500000000000,
        legacyBackup: false,
        label: 'Backup',
        capacity: 2000000000000,
        used: 500000000000,
        startOs: {
          'backup-server-id': {
            hostname: 'backup-server',
            version: '0.3.5',
            formatStatus: 'unknown',
            timestamp: new Date(Date.now() - 86400000).toISOString(),
          },
        },
        guid: 'UBUNTU_VG0000000000000000000000000000000000000000000000000',
        filesystem: null,
      },
    ],
    capacity: 2000000000000,
    guid: null,
    filesystem: null,
  },
  // 250 GB holding two StartOS pools - Preserve asks which one to keep
  {
    logicalname: '/dev/sdj',
    stablePath: '/dev/disk/by-path/mock-sdj',
    partitionTable: 'gpt',
    vendor: 'Samsung',
    model: '870 EVO',
    partitions: [
      {
        logicalname: '/dev/sdj4',
        stablePath: '/dev/disk/by-path/mock-sdj-part4',
        available: null,
        legacyBackup: false,
        label: null,
        capacity: 100 * GiB,
        used: null,
        startOs: {
          'old-server-id': {
            hostname: 'old-server',
            version: '0.3.5',
            formatStatus: 'unknown',
            timestamp: new Date().toISOString(),
          },
        },
        guid: 'EMBASSY_OLDPOOL0000000000000000000000000000000000000000000000',
        filesystem: null,
      },
      {
        logicalname: '/dev/sdj5',
        stablePath: '/dev/disk/by-path/mock-sdj-part5',
        available: null,
        legacyBackup: false,
        label: null,
        capacity: 100 * GiB,
        used: null,
        startOs: {
          'new-server-id': {
            hostname: 'new-server',
            version: '0.4.0',
            formatStatus: 'unknown',
            timestamp: new Date().toISOString(),
          },
        },
        guid: 'STARTOS_NEWPOOL0000000000000000000000000000000000000000000000',
        filesystem: null,
      },
    ],
    capacity: 250 * GiB,
    guid: null,
    filesystem: null,
  },
]

const PROGRESS: T.FullProgress = {
  overall: null,
  phases: [],
}

const ROOT_CA = `-----BEGIN CERTIFICATE-----
MIIDpzCCAo+gAwIBAgIRAIIuOarlQETlUQEOZJGZYdIwDQYJKoZIhvcNAQELBQAw
bTELMAkGA1UEBhMCVVMxFTATBgNVBAoMDEV4YW1wbGUgQ29ycDEOMAwGA1UECwwF
U2FsZXMxCzAJBgNVBAgMAldBMRgwFgYDVQQDDA93d3cuZXhhbXBsZS5jb20xEDAO
BgNVBAcMB1NlYXR0bGUwHhcNMjEwMzA4MTU0NjI3WhcNMjIwMzA4MTY0NjI3WjBt
MQswCQYDVQQGEwJVUzEVMBMGA1UECgwMRXhhbXBsZSBDb3JwMQ4wDAYDVQQLDAVT
YWxlczELMAkGA1UECAwCV0ExGDAWBgNVBAMMD3d3dy5leGFtcGxlLmNvbTEQMA4G
A1UEBwwHU2VhdHRsZTCCASIwDQYJKoZIhvcNAQEBBQADggEPADCCAQoCggEBAMP7
t5AKFZQ7abqkeyUjsBVIWRa9tCh8oge9u/LvCbxU738G4jssT+Oud3WMajIjuNow
cpc+0Q/e42ULO/6gTNrTs6OCOo9lV6G0Dprf/e91DWoKgPatem/pUjNyraifHZfu
b5mLHCfahjWXUQtc/sjmDQaZRK3Kar6ljlUBE/Le9NEyOAIkSLPzDtW8LXm4iwcU
BZrb828rKd1Aw9oI1+3bfzB6xXmzZxc5RLXveOCEhKGD32jKZ/RNFSC8AZAwJe+x
bTsys/lUOYFTuT8Bn0TGxR8x7Y4H75+F9BavY3v+WkLj4M+olN9dMR7Et9FMt4u4
YRokv5zp8zIb5iTne1kCAwEAAaNCMEAwDwYDVR0TAQH/BAUwAwEB/zAdBgNVHQ4E
FgQUaW3+r328uTLokog2TklmoBK+yt4wDgYDVR0PAQH/BAQDAgGGMA0GCSqGSIb3
DQEBCwUAA4IBAQAXjd/7UZ8RDE+PLWSDNGQdLemOBTcawF+tK+PzA4Evlmn9VuNc
g+x3oZvVZSDQBANUz0b9oPeo54aE38dW1zQm2qfTab8822aqeWMLyJ1dMsAgqYX2
t9+u6w3NzRCw8Pvz18V69+dFE5AeXmNP0Z5/gdz8H/NSpctjlzopbScRZKCSlPid
Rf3ZOPm9QP92YpWyYDkfAU04xdDo1vR0MYjKPkl4LjRqSU/tcCJnPMbJiwq+bWpX
2WJoEBXB/p15Kn6JxjI0ze2SnSI48JZ8it4fvxrhOo0VoLNIuCuNXJOwU17Rdl1W
YJidaq7je6k18AdgPA0Kh8y1XtfUH3fTaVw4
-----END CERTIFICATE-----`
