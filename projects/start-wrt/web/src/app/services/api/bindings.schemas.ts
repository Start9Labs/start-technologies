import { z } from 'zod'
const wire = <A extends z.ZodType, B extends z.ZodType>(input: A, output: B) =>
  z.codec(input, output, { decode: v => v as never, encode: v => v as never })
const object = <Shape extends z.core.$ZodLooseShape>(shape: Shape) =>
  z.object(shape).meta({ additionalProperties: true })
const empty: z.ZodType<{}, {}> = /* @__PURE__ */ object({})
const literal_0 = /* @__PURE__ */ z.string()
export const ActivityDeleteParams: z.ZodObject<{ id: z.ZodInt }> =
  /* @__PURE__ */ object({ id: z.int() }).meta({
    id: 'ActivityDeleteParams',
  })
export const ActivityEntry: z.ZodObject<{
  id: z.ZodInt
  timestamp: z.ZodString
  category: z.ZodString
  action: z.ZodString
  success: z.ZodBoolean
  summary: z.ZodString
  error: z.ZodOptional<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  id: z.int(),
  timestamp: z.string(),
  category: z.string(),
  action: z.string(),
  success: z.boolean(),
  summary: z.string(),
  error: z.string().nullable().optional(),
}).meta({
  id: 'ActivityEntry',
})
export const ActivityListParams: z.ZodObject<{
  offset: z.ZodDefault<z.ZodNullable<z.ZodInt>>
  limit: z.ZodDefault<z.ZodNullable<z.ZodInt>>
}> = /* @__PURE__ */ object({
  offset: z
    .int()
    .nullable()
    .default(() => null),
  limit: z
    .int()
    .nullable()
    .default(() => null),
}).meta({
  id: 'ActivityListParams',
})
export const AdoptApplyReq: z.ZodObject<{
  /**
   * Confirms replacing every remediable conflict.
   */
  resolveConflicts: z.ZodDefault<z.ZodBoolean>
  /**
   * The `adopt.status` plan being confirmed.
   */
  plan: z.ZodString
}> = /* @__PURE__ */ object({
  /**
   * Confirms replacing every remediable conflict.
   */
  resolveConflicts: z
    .boolean()
    .default(() => false)
    .meta({
      description: 'Confirms replacing every remediable conflict.',
    }),
  /**
   * The `adopt.status` plan being confirmed.
   */
  plan: z.string().meta({
    description: 'The `adopt.status` plan being confirmed.',
  }),
}).meta({
  id: 'AdoptApplyReq',
})
export const AdoptChange: z.ZodObject<{
  file: z.ZodString
  what: z.ZodString
}> = /* @__PURE__ */ object({ file: z.string(), what: z.string() }).meta({
  id: 'AdoptChange',
})
export const AnyVerifyingKey: typeof literal_0 = /* @__PURE__ */ literal_0.meta(
  {
    id: 'AnyVerifyingKey',
  },
)
export const ApChannel: z.ZodObject<{
  channel: z.ZodInt
  /**
   * Widths in MHz whose every bonded channel is usable.
   */
  widths: z.ZodArray<z.ZodInt>
}> = /* @__PURE__ */ object({
  channel: z.int(),
  /**
   * Widths in MHz whose every bonded channel is usable.
   */
  widths: z.array(z.int()).meta({
    description: 'Widths in MHz whose every bonded channel is usable.',
  }),
}).meta({
  id: 'ApChannel',
})

/**
 * One automatic port use for the published-ports UI.
 */
export const AutomaticPortUse: z.ZodObject<{
  /**
   * UCI section name (`apf_<mac>_<extport>`).
   */
  id: z.ZodString
  /**
   * Which mechanism created it ("PCP", "UPnP", or "SNI").
   */
  kind: z.ZodString
  device_mac: z.ZodString
  device_name: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * Forward target address on the LAN.
   */
  internal_ip: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * Internal port (or range).
   */
  ports: z.ZodString
  /**
   * External port (or range) on the WAN.
   */
  public_ports: z.ZodString
  /**
   * Seconds until the lease expires if not renewed (None when the daemon
   * isn't tracking it yet, e.g. right after boot).
   */
  expires_secs: z.ZodDefault<z.ZodNullable<z.ZodInt>>
  /**
   * Hostname for an SNI route; absent for plain forwards.
   */
  hostname: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  /**
   * UCI section name (`apf_<mac>_<extport>`).
   */
  id: z.string().meta({
    description: 'UCI section name (`apf_<mac>_<extport>`).',
  }),
  /**
   * Which mechanism created it ("PCP", "UPnP", or "SNI").
   */
  kind: z.string().meta({
    description: 'Which mechanism created it ("PCP", "UPnP", or "SNI").',
  }),
  device_mac: z.string(),
  device_name: z
    .string()
    .nullable()
    .default(() => null),
  /**
   * Forward target address on the LAN.
   */
  internal_ip: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description: 'Forward target address on the LAN.',
    }),
  /**
   * Internal port (or range).
   */
  ports: z.string().meta({
    description: 'Internal port (or range).',
  }),
  /**
   * External port (or range) on the WAN.
   */
  public_ports: z.string().meta({
    description: 'External port (or range) on the WAN.',
  }),
  /**
   * Seconds until the lease expires if not renewed (None when the daemon
   * isn't tracking it yet, e.g. right after boot).
   */
  expires_secs: z
    .int()
    .nullable()
    .default(() => null)
    .meta({
      description:
        "Seconds until the lease expires if not renewed (None when the daemon\nisn't tracking it yet, e.g. right after boot).",
    }),
  /**
   * Hostname for an SNI route; absent for plain forwards.
   */
  hostname: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description: 'Hostname for an SNI route; absent for plain forwards.',
    }),
}).meta({
  id: 'AutomaticPortUse',
  description: 'One automatic port use for the published-ports UI.',
})
export const BackupCreateParams: z.ZodObject<{ password: z.ZodString }> =
  /* @__PURE__ */ object({ password: z.string() }).meta({
    id: 'BackupCreateParams',
  })
export const BackupRestoreParams: z.ZodObject<{
  password: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  password: z
    .string()
    .nullable()
    .default(() => null),
}).meta({
  id: 'BackupRestoreParams',
})
export const BlackoutSetResult: z.ZodObject<{
  /**
   * True (and nothing applied) when a window covers the current time and the
   * caller hasn't confirmed yet. False once the change is applied.
   */
  pendingImmediateBlackout: z.ZodBoolean
}> = /* @__PURE__ */ object({
  /**
   * True (and nothing applied) when a window covers the current time and the
   * caller hasn't confirmed yet. False once the change is applied.
   */
  pendingImmediateBlackout: z.boolean().meta({
    description:
      "True (and nothing applied) when a window covers the current time and the\ncaller hasn't confirmed yet. False once the change is applied.",
  }),
}).meta({
  id: 'BlackoutSetResult',
})
export const BlackoutWindow: z.ZodObject<{
  startTime: z.ZodString
  endTime: z.ZodString
  days: z.ZodTuple<
    [
      z.ZodBoolean,
      z.ZodBoolean,
      z.ZodBoolean,
      z.ZodBoolean,
      z.ZodBoolean,
      z.ZodBoolean,
      z.ZodBoolean,
    ],
    null
  >
}> = /* @__PURE__ */ object({
  startTime: z.string(),
  endTime: z.string(),
  days: z.tuple([
    z.boolean(),
    z.boolean(),
    z.boolean(),
    z.boolean(),
    z.boolean(),
    z.boolean(),
    z.boolean(),
  ]),
}).meta({
  id: 'BlackoutWindow',
})
export const CheckInitializedRes: z.ZodObject<{ initialized: z.ZodBoolean }> =
  /* @__PURE__ */ object({ initialized: z.boolean() }).meta({
    id: 'CheckInitializedRes',
  })
export const ConfigProblem: z.ZodEnum<{
  syntax: 'syntax'
  value: 'value'
  missing: 'missing'
  unsupported: 'unsupported'
  unnamed: 'unnamed'
  absent: 'absent'
  extra: 'extra'
  unmanaged: 'unmanaged'
}> = /* @__PURE__ */ z
  .enum([
    'syntax',
    'value',
    'missing',
    'unsupported',
    'unnamed',
    'absent',
    'extra',
    'unmanaged',
  ])
  .meta({
    id: 'ConfigProblem',
  })

/**
 * A page of the StartWRT UI, named by its route. Settings, which holds the recovery tools,
 * is never one.
 */
export const ConfigView: z.ZodEnum<{
  wan: 'wan'
  'published-ports': 'published-ports'
  outbound: 'outbound'
  lan: 'lan'
  devices: 'devices'
  profiles: 'profiles'
  ethernet: 'ethernet'
  wifi: 'wifi'
  inbound: 'inbound'
}> = /* @__PURE__ */ z
  .enum([
    'wan',
    'published-ports',
    'outbound',
    'lan',
    'devices',
    'profiles',
    'ethernet',
    'wifi',
    'inbound',
  ])
  .meta({
    id: 'ConfigView',
    description:
      'A page of the StartWRT UI, named by its route. Settings, which holds the recovery tools,\nis never one.',
  })

/**
 * A requirement the router's configuration contradicts. Without a remedy it blocks adoption.
 */
export const Conflict: z.ZodObject<{
  file: z.ZodString
  found: z.ZodString
  requirement: z.ZodString
  remedy: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  file: z.string(),
  found: z.string(),
  requirement: z.string(),
  remedy: z
    .string()
    .nullable()
    .default(() => null),
}).meta({
  id: 'Conflict',
  description:
    "A requirement the router's configuration contradicts. Without a remedy it blocks adoption.",
})
export const DataUsagePeriod: z.ZodEnum<{
  week: 'week'
  month: 'month'
  '3months': '3months'
}> = /* @__PURE__ */ z.enum(['week', 'month', '3months']).meta({
  id: 'DataUsagePeriod',
})
export const DataUsagePoint: z.ZodObject<{
  timestamp: z.ZodInt
  upload: z.ZodInt
  download: z.ZodInt
}> = /* @__PURE__ */ object({
  timestamp: z.int(),
  upload: z.int(),
  download: z.int(),
}).meta({
  id: 'DataUsagePoint',
})
export const DdnsProvider: z.ZodEnum<{
  dyndns: 'dyndns'
  noip: 'noip'
  cloudflare: 'cloudflare'
  duckdns: 'duckdns'
  freedns: 'freedns'
}> = /* @__PURE__ */ z
  .enum(['dyndns', 'noip', 'cloudflare', 'duckdns', 'freedns'])
  .meta({
    id: 'DdnsProvider',
  })
export const DeleteArgs: z.ZodObject<{
  /**
   * Profile interface name
   */
  profile: z.ZodString
}> = /* @__PURE__ */ object({
  /**
   * Profile interface name
   */
  profile: z.string().meta({
    description: 'Profile interface name',
  }),
}).meta({
  id: 'DeleteArgs',
})

/**
 * A published port deleted with the profile it forwards into.
 */
export const DeletedPublishedPort: z.ZodObject<{
  id: z.ZodString
  label: z.ZodString
  mac: z.ZodString
  name: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  id: z.string(),
  label: z.string(),
  mac: z.string(),
  name: z
    .string()
    .nullable()
    .default(() => null),
}).meta({
  id: 'DeletedPublishedPort',
  description: 'A published port deleted with the profile it forwards into.',
})
export const DeletedReservation: z.ZodObject<{
  mac: z.ZodString
  name: z.ZodDefault<z.ZodNullable<z.ZodString>>
  ipv4: z.ZodString
}> = /* @__PURE__ */ object({
  mac: z.string(),
  name: z
    .string()
    .nullable()
    .default(() => null),
  ipv4: z.string(),
}).meta({
  id: 'DeletedReservation',
})

/**
 * A device that keeps a reservation or published port for the profile it is
 * leaving. They apply again when it returns.
 */
export const DeviceLeavingProfile: z.ZodObject<{
  mac: z.ZodString
  name: z.ZodDefault<z.ZodNullable<z.ZodString>>
  profile: z.ZodString
}> = /* @__PURE__ */ object({
  mac: z.string(),
  name: z
    .string()
    .nullable()
    .default(() => null),
  profile: z.string(),
}).meta({
  id: 'DeviceLeavingProfile',
  description:
    'A device that keeps a reservation or published port for the profile it is\nleaving. They apply again when it returns.',
})
export const DeviceMacReq: z.ZodObject<{ mac: z.ZodString }> =
  /* @__PURE__ */ object({ mac: z.string() }).meta({
    id: 'DeviceMacReq',
  })
export const DeviceStatus: z.ZodEnum<{ online: 'online'; offline: 'offline' }> =
  /* @__PURE__ */ z.enum(['online', 'offline']).meta({
    id: 'DeviceStatus',
  })
export const DeviceUpdateReq: z.ZodObject<{
  mac: z.ZodString
  /**
   * Absent leaves the assigned name untouched; empty clears it. Otherwise
   * it must pass [`validate_device_name`].
   */
  name: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * On: `ipv4` becomes the reservation in the profile whose subnet holds it.
   * Off: the reservation `ipv4` names is deleted; with `ipv4` empty, the one
   * in the profile the device is on.
   */
  ipv4_static: z.ZodBoolean
  ipv4: z.ZodString
  /**
   * Reservations to delete, by address.
   */
  remove_ipv4_reservations: z.ZodDefault<z.ZodArray<z.ZodString>>
}> = /* @__PURE__ */ object({
  mac: z.string(),
  /**
   * Absent leaves the assigned name untouched; empty clears it. Otherwise
   * it must pass [`validate_device_name`].
   */
  name: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description:
        'Absent leaves the assigned name untouched; empty clears it. Otherwise\nit must pass [`validate_device_name`].',
    }),
  /**
   * On: `ipv4` becomes the reservation in the profile whose subnet holds it.
   * Off: the reservation `ipv4` names is deleted; with `ipv4` empty, the one
   * in the profile the device is on.
   */
  ipv4_static: z.boolean().meta({
    description:
      'On: `ipv4` becomes the reservation in the profile whose subnet holds it.\nOff: the reservation `ipv4` names is deleted; with `ipv4` empty, the one\nin the profile the device is on.',
  }),
  ipv4: z.string(),
  /**
   * Reservations to delete, by address.
   */
  remove_ipv4_reservations: z
    .array(z.string())
    .default(() => [])
    .meta({
      description: 'Reservations to delete, by address.',
    }),
}).meta({
  id: 'DeviceUpdateReq',
})
export const DirGetArgs: z.ZodObject<{ path: z.ZodString }> =
  /* @__PURE__ */ object({ path: z.string() }).meta({
    id: 'DirGetArgs',
  })
export const DiskState: z.ZodObject<{
  /**
   * An eMMC device was found.
   */
  emmcFound: z.ZodBoolean
  /**
   * The eMMC has existing firmware (rootfs partition present).
   */
  hasFirmware: z.ZodBoolean
}> = /* @__PURE__ */ object({
  /**
   * An eMMC device was found.
   */
  emmcFound: z.boolean().meta({
    description: 'An eMMC device was found.',
  }),
  /**
   * The eMMC has existing firmware (rootfs partition present).
   */
  hasFirmware: z.boolean().meta({
    description: 'The eMMC has existing firmware (rootfs partition present).',
  }),
}).meta({
  id: 'DiskState',
})

/**
 * What a list's forwarder does with answers whose DNSSEC signatures fail.
 */
export const DnsDnssec: z.ZodEnum<{
  off: 'off'
  check: 'check'
  enforce: 'enforce'
}> = /* @__PURE__ */ z.enum(['off', 'check', 'enforce']).meta({
  id: 'DnsDnssec',
  description:
    "What a list's forwarder does with answers whose DNSSEC signatures fail.",
})
export const DnsMethod: z.ZodEnum<{
  fastest: 'fastest'
  in_order: 'in_order'
  random: 'random'
}> = /* @__PURE__ */ z.enum(['fastest', 'in_order', 'random']).meta({
  id: 'DnsMethod',
})
export const DnsMode: z.ZodEnum<{ isp: 'isp'; custom: 'custom' }> =
  /* @__PURE__ */ z.enum(['isp', 'custom']).meta({
    id: 'DnsMode',
  })

/**
 * Anonymized DNSCrypt relays for a DNSCrypt server.
 */
export const DnsRelayMode: z.ZodEnum<{
  off: 'off'
  automatic: 'automatic'
  chosen: 'chosen'
}> = /* @__PURE__ */ z.enum(['off', 'automatic', 'chosen']).meta({
  id: 'DnsRelayMode',
  description: 'Anonymized DNSCrypt relays for a DNSCrypt server.',
})
export const DnsTransport: z.ZodEnum<{
  plain: 'plain'
  tls: 'tls'
  https: 'https'
  dnscrypt: 'dnscrypt'
}> = /* @__PURE__ */ z.enum(['plain', 'tls', 'https', 'dnscrypt']).meta({
  id: 'DnsTransport',
})

/**
 * One resolver or relay from a list.
 */
export const DnscryptPreset: z.ZodObject<{
  name: z.ZodString
  /**
   * The first line of the list's description.
   */
  description: z.ZodString
  /**
   * `address:port`.
   */
  address: z.ZodString
  /**
   * The name that a server's certificate is published under, such as `2.dnscrypt-cert.quad9.net`.
   */
  providerName: z.ZodDefault<z.ZodNullable<z.ZodString>>
  stamp: z.ZodString
}> = /* @__PURE__ */ object({
  name: z.string(),
  /**
   * The first line of the list's description.
   */
  description: z.string().meta({
    description: "The first line of the list's description.",
  }),
  /**
   * `address:port`.
   */
  address: z.string().meta({
    description: '`address:port`.',
  }),
  /**
   * The name that a server's certificate is published under, such as `2.dnscrypt-cert.quad9.net`.
   */
  providerName: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description:
        "The name that a server's certificate is published under, such as `2.dnscrypt-cert.quad9.net`.",
    }),
  stamp: z.string(),
}).meta({
  id: 'DnscryptPreset',
  description: 'One resolver or relay from a list.',
})
export const EncryptedWire: z.ZodObject<{ encrypted: z.ZodUnknown }> =
  /* @__PURE__ */ object({ encrypted: z.unknown() }).meta({
    id: 'EncryptedWire',
  })
export const ExecReq: z.ZodObject<{
  command: z.ZodString
  args: z.ZodArray<z.ZodString>
  /**
   * Timeout in milliseconds
   */
  timeout: z.ZodInt
}> = /* @__PURE__ */ object({
  command: z.string(),
  args: z.array(z.string()),
  /**
   * Timeout in milliseconds
   */
  timeout: z.int().meta({
    description: 'Timeout in milliseconds',
  }),
}).meta({
  id: 'ExecReq',
})
export const ExecRes: z.ZodObject<{
  stdout: z.ZodString
  stderr: z.ZodString
  exitCode: z.ZodInt
}> = /* @__PURE__ */ object({
  stdout: z.string(),
  stderr: z.string(),
  exitCode: z.int(),
}).meta({
  id: 'ExecRes',
})
export const FileContents: z.ZodObject<{
  contents: z.ZodString
  modified: z.ZodString
}> = /* @__PURE__ */ object({
  contents: z.string(),
  modified: z.string(),
}).meta({
  id: 'FileContents',
})
export const FileType: z.ZodEnum<{
  'regular-file': 'regular-file'
  directory: 'directory'
  symlink: 'symlink'
  'block-device': 'block-device'
  'char-device': 'char-device'
  fifo: 'fifo'
  socket: 'socket'
}> = /* @__PURE__ */ z
  .enum([
    'regular-file',
    'directory',
    'symlink',
    'block-device',
    'char-device',
    'fifo',
    'socket',
  ])
  .meta({
    id: 'FileType',
  })
export const FlashMode: z.ZodEnum<{
  update: 'update'
  'fresh-start': 'fresh-start'
}> = /* @__PURE__ */ z.enum(['update', 'fresh-start']).meta({
  id: 'FlashMode',
})
export const FollowLogsParams: typeof empty = /* @__PURE__ */ empty.meta({
  id: 'FollowLogsParams',
})
export const GetArgs: z.ZodObject<{ names: z.ZodArray<z.ZodString> }> =
  /* @__PURE__ */ object({ names: z.array(z.string()) }).meta({
    id: 'GetArgs',
  })
export const GetFileArgs: z.ZodObject<{ path: z.ZodString }> =
  /* @__PURE__ */ object({ path: z.string() }).meta({
    id: 'GetFileArgs',
  })
export const Guid: typeof literal_0 = /* @__PURE__ */ literal_0.meta({
  id: 'Guid',
})

/**
 * Proof that a set of auth keys was unenrolled — removed from the persisted
 * and ephemeral signer stores with any continuations they opened killed.
 * Obtained via [`SignatureAuthorizationContext::unenroll`], or [`Self::unenroll`]
 * from inside a db transaction.
 */
export const HasUnenrolledKeys: z.ZodNull = /* @__PURE__ */ z.null().meta({
  id: 'HasUnenrolledKeys',
  description:
    'Proof that a set of auth keys was unenrolled — removed from the persisted\nand ephemeral signer stores with any continuations they opened killed.\nObtained via [`SignatureAuthorizationContext::unenroll`], or [`Self::unenroll`]\nfrom inside a db transaction.',
})
export const InjectedDnsRecord: z.ZodObject<{
  name: z.ZodString
  rtype: z.ZodString
  value: z.ZodString
  ttl: z.ZodInt
  /**
   * The injecting device's address, when known.
   */
  source: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * Owning LAN device MAC (uppercase); absent for a WireGuard peer.
   */
  owner_mac: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * Owning inbound-VPN peer public key; absent for a LAN device.
   */
  owner_peer: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * Display name of the owning LAN device, when one is known.
   */
  device_name: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * Profile interface whose subnet the record was injected from.
   */
  profile: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  name: z.string(),
  rtype: z.string(),
  value: z.string(),
  ttl: z.int(),
  /**
   * The injecting device's address, when known.
   */
  source: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description: "The injecting device's address, when known.",
    }),
  /**
   * Owning LAN device MAC (uppercase); absent for a WireGuard peer.
   */
  owner_mac: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description:
        'Owning LAN device MAC (uppercase); absent for a WireGuard peer.',
    }),
  /**
   * Owning inbound-VPN peer public key; absent for a LAN device.
   */
  owner_peer: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description:
        'Owning inbound-VPN peer public key; absent for a LAN device.',
    }),
  /**
   * Display name of the owning LAN device, when one is known.
   */
  device_name: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description: 'Display name of the owning LAN device, when one is known.',
    }),
  /**
   * Profile interface whose subnet the record was injected from.
   */
  profile: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description:
        'Profile interface whose subnet the record was injected from.',
    }),
}).meta({
  id: 'InjectedDnsRecord',
})
export const IoFormat: z.ZodEnum<{
  json: 'json'
  'json-pretty': 'json-pretty'
  yaml: 'yaml'
  cbor: 'cbor'
  toml: 'toml'
  'toml-pretty': 'toml-pretty'
}> = /* @__PURE__ */ z
  .enum(['json', 'json-pretty', 'yaml', 'cbor', 'toml', 'toml-pretty'])
  .meta({
    id: 'IoFormat',
  })
export const Ipv4Reservation: z.ZodObject<{
  ipv4: z.ZodString
  /**
   * The profile whose subnet holds it; `None` when no profile's does.
   */
  profile: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * DHCP gives it to the device on the profile it is on.
   */
  active: z.ZodBoolean
}> = /* @__PURE__ */ object({
  ipv4: z.string(),
  /**
   * The profile whose subnet holds it; `None` when no profile's does.
   */
  profile: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description:
        "The profile whose subnet holds it; `None` when no profile's does.",
    }),
  /**
   * DHCP gives it to the device on the profile it is on.
   */
  active: z.boolean().meta({
    description: 'DHCP gives it to the device on the profile it is on.',
  }),
}).meta({
  id: 'Ipv4Reservation',
})
export const LanIpv4Response: z.ZodObject<{
  address: z.ZodString
  netmask: z.ZodString
}> = /* @__PURE__ */ object({ address: z.string(), netmask: z.string() }).meta({
  id: 'LanIpv4Response',
})
export const LanIpv4SetRequest: z.ZodObject<{
  address: z.ZodString
  /**
   * When true, forcibly delete VPN peers that would break due to block change.
   */
  force: z.ZodDefault<z.ZodBoolean>
}> = /* @__PURE__ */ object({
  address: z.string(),
  /**
   * When true, forcibly delete VPN peers that would break due to block change.
   */
  force: z
    .boolean()
    .default(() => false)
    .meta({
      description:
        'When true, forcibly delete VPN peers that would break due to block change.',
    }),
}).meta({
  id: 'LanIpv4SetRequest',
})
export const LanIpv6Response: z.ZodObject<{
  slaac: z.ZodBoolean
  dhcpv6: z.ZodBoolean
  /**
   * LAN prefix length in effect: the configured length, lengthened to the
   * delegated prefix when shorter.
   */
  prefix: z.ZodInt
  /**
   * Current IPv6 address (if assigned)
   */
  ip6addr: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * Length of the global prefix the ISP delegated; null without one.
   */
  delegated_prefix: z.ZodDefault<z.ZodNullable<z.ZodInt>>
}> = /* @__PURE__ */ object({
  slaac: z.boolean(),
  dhcpv6: z.boolean(),
  /**
   * LAN prefix length in effect: the configured length, lengthened to the
   * delegated prefix when shorter.
   */
  prefix: z.int().meta({
    description:
      'LAN prefix length in effect: the configured length, lengthened to the\ndelegated prefix when shorter.',
  }),
  /**
   * Current IPv6 address (if assigned)
   */
  ip6addr: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description: 'Current IPv6 address (if assigned)',
    }),
  /**
   * Length of the global prefix the ISP delegated; null without one.
   */
  delegated_prefix: z
    .int()
    .nullable()
    .default(() => null)
    .meta({
      description:
        'Length of the global prefix the ISP delegated; null without one.',
    }),
}).meta({
  id: 'LanIpv6Response',
})
export const LanIpv6SetRequest: z.ZodObject<{
  slaac: z.ZodBoolean
  dhcpv6: z.ZodBoolean
  /**
   * Absent keeps the configured prefix length.
   */
  prefix: z.ZodDefault<z.ZodNullable<z.ZodInt>>
}> = /* @__PURE__ */ object({
  slaac: z.boolean(),
  dhcpv6: z.boolean(),
  /**
   * Absent keeps the configured prefix length.
   */
  prefix: z
    .int()
    .nullable()
    .default(() => null)
    .meta({
      description: 'Absent keeps the configured prefix length.',
    }),
}).meta({
  id: 'LanIpv6SetRequest',
})
export const ListKeysParams: typeof empty = /* @__PURE__ */ empty.meta({
  id: 'ListKeysParams',
})
export const LogEntry: z.ZodObject<{
  timestamp: z.ZodString
  message: z.ZodString
}> = /* @__PURE__ */ object({
  timestamp: z.string(),
  message: z.string(),
}).meta({
  id: 'LogEntry',
})
export const LogoutParams: typeof empty = /* @__PURE__ */ empty.meta({
  id: 'LogoutParams',
})
export const MacStrategy: z.ZodEnum<{ router: 'router'; custom: 'custom' }> =
  /* @__PURE__ */ z.enum(['router', 'custom']).meta({
    id: 'MacStrategy',
  })
export const OutboundVpnCreateResponse: z.ZodObject<{ id: z.ZodString }> =
  /* @__PURE__ */ object({ id: z.string() }).meta({
    id: 'OutboundVpnCreateResponse',
  })
export const OutboundVpnDeleteRequest: z.ZodObject<{ id: z.ZodString }> =
  /* @__PURE__ */ object({ id: z.string() }).meta({
    id: 'OutboundVpnDeleteRequest',
  })
export const OutboundVpnSetEnabledRequest: z.ZodObject<{
  id: z.ZodString
  enabled: z.ZodBoolean
}> = /* @__PURE__ */ object({ id: z.string(), enabled: z.boolean() }).meta({
  id: 'OutboundVpnSetEnabledRequest',
})
export const OutboundVpnStatus: z.ZodEnum<{
  disabled: 'disabled'
  connected: 'connected'
  idle: 'idle'
  'not-responding': 'not-responding'
}> = /* @__PURE__ */ z
  .enum(['disabled', 'connected', 'idle', 'not-responding'])
  .meta({
    id: 'OutboundVpnStatus',
  })

/**
 * Response from adding a peer
 */
export const PeerAddResponse: z.ZodObject<{
  /**
   * WireGuard client configuration. Its private key is a placeholder when the request supplied the public key.
   */
  client_config: z.ZodString
  /**
   * The public key of the peer
   */
  public_key: z.ZodString
  /**
   * The assigned IP address
   */
  ip: z.ZodString
}> = /* @__PURE__ */ object({
  /**
   * WireGuard client configuration. Its private key is a placeholder when the request supplied the public key.
   */
  client_config: z.string().meta({
    description:
      'WireGuard client configuration. Its private key is a placeholder when the request supplied the public key.',
  }),
  /**
   * The public key of the peer
   */
  public_key: z.string().meta({
    description: 'The public key of the peer',
  }),
  /**
   * The assigned IP address
   */
  ip: z.string().meta({
    description: 'The assigned IP address',
  }),
}).meta({
  id: 'PeerAddResponse',
  description: 'Response from adding a peer',
})
export const PeerConfigArgs: z.ZodObject<{
  /**
   * Profile interface name
   */
  profile: z.ZodString
  /**
   * Public key of the peer
   */
  public_key: z.ZodString
}> = /* @__PURE__ */ object({
  /**
   * Profile interface name
   */
  profile: z.string().meta({
    description: 'Profile interface name',
  }),
  /**
   * Public key of the peer
   */
  public_key: z.string().meta({
    description: 'Public key of the peer',
  }),
}).meta({
  id: 'PeerConfigArgs',
})

/**
 * A peer's client configuration, without its keys
 */
export const PeerConfigResponse: z.ZodObject<{
  /**
   * WireGuard client configuration with placeholders for the private and preshared keys
   */
  client_config: z.ZodString
}> = /* @__PURE__ */ object({
  /**
   * WireGuard client configuration with placeholders for the private and preshared keys
   */
  client_config: z.string().meta({
    description:
      'WireGuard client configuration with placeholders for the private and preshared keys',
  }),
}).meta({
  id: 'PeerConfigResponse',
  description: "A peer's client configuration, without its keys",
})
export const PeerDeleteArgs: z.ZodObject<{
  /**
   * Profile interface name
   */
  profile: z.ZodString
  /**
   * Public key of the peer to delete
   */
  public_key: z.ZodString
}> = /* @__PURE__ */ object({
  /**
   * Profile interface name
   */
  profile: z.string().meta({
    description: 'Profile interface name',
  }),
  /**
   * Public key of the peer to delete
   */
  public_key: z.string().meta({
    description: 'Public key of the peer to delete',
  }),
}).meta({
  id: 'PeerDeleteArgs',
})
export const PeerReissueArgs: z.ZodObject<{
  /**
   * Profile interface name
   */
  profile: z.ZodString
  /**
   * Public key of the peer to replace
   */
  public_key: z.ZodString
}> = /* @__PURE__ */ object({
  /**
   * Profile interface name
   */
  profile: z.string().meta({
    description: 'Profile interface name',
  }),
  /**
   * Public key of the peer to replace
   */
  public_key: z.string().meta({
    description: 'Public key of the peer to replace',
  }),
}).meta({
  id: 'PeerReissueArgs',
})
export const PeerRenameArgs: z.ZodObject<{
  /**
   * Profile interface name
   */
  profile: z.ZodString
  /**
   * Public key of the peer to rename
   */
  public_key: z.ZodString
  /**
   * New human-readable name for the peer
   */
  name: z.ZodString
}> = /* @__PURE__ */ object({
  /**
   * Profile interface name
   */
  profile: z.string().meta({
    description: 'Profile interface name',
  }),
  /**
   * Public key of the peer to rename
   */
  public_key: z.string().meta({
    description: 'Public key of the peer to rename',
  }),
  /**
   * New human-readable name for the peer
   */
  name: z.string().meta({
    description: 'New human-readable name for the peer',
  }),
}).meta({
  id: 'PeerRenameArgs',
})
export const PeerSetDnsInjectionArgs: z.ZodObject<{
  /**
   * Profile interface name
   */
  profile: z.ZodString
  /**
   * Public key of the peer
   */
  public_key: z.ZodString
  /**
   * Grant rather than revoke the permission
   */
  allow: z.ZodBoolean
}> = /* @__PURE__ */ object({
  /**
   * Profile interface name
   */
  profile: z.string().meta({
    description: 'Profile interface name',
  }),
  /**
   * Public key of the peer
   */
  public_key: z.string().meta({
    description: 'Public key of the peer',
  }),
  /**
   * Grant rather than revoke the permission
   */
  allow: z.boolean().meta({
    description: 'Grant rather than revoke the permission',
  }),
}).meta({
  id: 'PeerSetDnsInjectionArgs',
})
export const ProfileId: z.ZodObject<{
  fullname: z.ZodString
  interface: z.ZodString
  vlan_tag: z.ZodInt
}> = /* @__PURE__ */ object({
  fullname: z.string(),
  interface: z.string(),
  vlan_tag: z.int(),
}).meta({
  id: 'ProfileId',
})
export const ProfileIdOpt: z.ZodObject<{
  fullname: z.ZodDefault<z.ZodNullable<z.ZodString>>
  interface: z.ZodDefault<z.ZodNullable<z.ZodString>>
  vlan_tag: z.ZodDefault<z.ZodNullable<z.ZodInt>>
}> = /* @__PURE__ */ object({
  fullname: z
    .string()
    .nullable()
    .default(() => null),
  interface: z
    .string()
    .nullable()
    .default(() => null),
  vlan_tag: z
    .int()
    .nullable()
    .default(() => null),
}).meta({
  id: 'ProfileIdOpt',
})
export const ProgressUnits: z.ZodEnum<{ bytes: 'bytes'; steps: 'steps' }> =
  /* @__PURE__ */ z.enum(['bytes', 'steps']).meta({
    id: 'ProgressUnits',
  })
export const Protocol: z.ZodEnum<{
  tcp: 'tcp'
  udp: 'udp'
  'tcp+udp': 'tcp+udp'
}> = /* @__PURE__ */ z.enum(['tcp', 'udp', 'tcp+udp']).meta({
  id: 'Protocol',
})
export const PublishedPortStatus: z.ZodEnum<{
  active: 'active'
  partial: 'partial'
  paused: 'paused'
  inactive: 'inactive'
  error: 'error'
  disabled: 'disabled'
}> = /* @__PURE__ */ z
  .enum(['active', 'partial', 'paused', 'inactive', 'error', 'disabled'])
  .meta({
    id: 'PublishedPortStatus',
  })
export const RemoveUsbPortRequest: z.ZodObject<{
  /**
   * The port's name among `usb_ports`.
   */
  port: z.ZodString
}> = /* @__PURE__ */ object({
  /**
   * The port's name among `usb_ports`.
   */
  port: z.string().meta({
    description: "The port's name among `usb_ports`.",
  }),
}).meta({
  id: 'RemoveUsbPortRequest',
})
export const ResetPasswordParams: z.ZodObject<{
  oldPassword: z.ZodString
  newPassword: z.ZodString
}> = /* @__PURE__ */ object({
  oldPassword: z.string(),
  newPassword: z.string(),
}).meta({
  id: 'ResetPasswordParams',
})
export const ScheduleGetParams: z.ZodObject<{ interface: z.ZodString }> =
  /* @__PURE__ */ object({ interface: z.string() }).meta({
    id: 'ScheduleGetParams',
  })
export const ScheduleWindow: z.ZodObject<{
  startTime: z.ZodString
  endTime: z.ZodString
  days: z.ZodTuple<
    [
      z.ZodBoolean,
      z.ZodBoolean,
      z.ZodBoolean,
      z.ZodBoolean,
      z.ZodBoolean,
      z.ZodBoolean,
      z.ZodBoolean,
    ],
    null
  >
}> = /* @__PURE__ */ object({
  startTime: z.string(),
  endTime: z.string(),
  days: z.tuple([
    z.boolean(),
    z.boolean(),
    z.boolean(),
    z.boolean(),
    z.boolean(),
    z.boolean(),
    z.boolean(),
  ]),
}).meta({
  id: 'ScheduleWindow',
})
export const Section: z.ZodObject<{
  ty: z.ZodString
  name: z.ZodDefault<z.ZodNullable<z.ZodString>>
  options: z.ZodRecord<z.ZodString, z.ZodString>
  lists: z.ZodRecord<z.ZodString, z.ZodArray<z.ZodString>>
}> = /* @__PURE__ */ object({
  ty: z.string(),
  name: z
    .string()
    .nullable()
    .default(() => null),
  options: z.record(z.string(), z.string()),
  lists: z.record(z.string(), z.array(z.string())),
}).meta({
  id: 'Section',
})
export const Session: z.ZodObject<{
  /**
   * A friendly name for the key, if one was assigned at enrollment (e.g.
   * tunnel device keys). UI-enrolled keys are unnamed.
   */
  name: z.ZodDefault<z.ZodNullable<z.ZodString>>
  loggedIn: z.ZodCodec<z.ZodOptional<z.ZodString>, z.ZodString>
  lastActive: z.ZodCodec<z.ZodOptional<z.ZodString>, z.ZodString>
  userAgent: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  /**
   * A friendly name for the key, if one was assigned at enrollment (e.g.
   * tunnel device keys). UI-enrolled keys are unnamed.
   */
  name: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description:
        'A friendly name for the key, if one was assigned at enrollment (e.g.\ntunnel device keys). UI-enrolled keys are unnamed.',
    }),
  loggedIn: wire(z.string().optional(), z.string()),
  lastActive: wire(z.string().optional(), z.string()),
  userAgent: z
    .string()
    .nullable()
    .default(() => null),
}).meta({
  id: 'Session',
})
export const SetAutoForwardRequest: z.ZodObject<{
  mac: z.ZodString
  allow: z.ZodBoolean
}> = /* @__PURE__ */ object({ mac: z.string(), allow: z.boolean() }).meta({
  id: 'SetAutoForwardRequest',
})
export const SetDnsInjectionReq: z.ZodObject<{
  mac: z.ZodString
  allow: z.ZodBoolean
}> = /* @__PURE__ */ object({ mac: z.string(), allow: z.boolean() }).meta({
  id: 'SetDnsInjectionReq',
})
export const SetFileArgs: z.ZodObject<{
  path: z.ZodString
  contents: z.ZodString
  modified: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  path: z.string(),
  contents: z.string(),
  modified: z
    .string()
    .nullable()
    .default(() => null),
}).meta({
  id: 'SetFileArgs',
})
export const SetPreferencesReq: z.ZodObject<{
  language: z.ZodDefault<z.ZodNullable<z.ZodString>>
  theme: z.ZodDefault<z.ZodNullable<z.ZodString>>
  remoteAccess: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  language: z
    .string()
    .nullable()
    .default(() => null),
  theme: z
    .string()
    .nullable()
    .default(() => null),
  remoteAccess: z
    .string()
    .nullable()
    .default(() => null),
}).meta({
  id: 'SetPreferencesReq',
})
export const SetRouterAdvertisementsReq: z.ZodObject<{
  mac: z.ZodString
  allow: z.ZodBoolean
}> = /* @__PURE__ */ object({ mac: z.string(), allow: z.boolean() }).meta({
  id: 'SetRouterAdvertisementsReq',
})
export const SetTimezoneParams: z.ZodObject<{
  /**
   * IANA timezone name, e.g. "America/New_York"
   */
  timezone: z.ZodString
}> = /* @__PURE__ */ object({
  /**
   * IANA timezone name, e.g. "America/New_York"
   */
  timezone: z.string().meta({
    description: 'IANA timezone name, e.g. "America/New_York"',
  }),
}).meta({
  id: 'SetTimezoneParams',
})

/**
 * Legacy NDJSON adds Complete/Error; typed RPC carries completion in its terminal.
 */
export const SetupEvent: z.ZodUnion<
  readonly [
    z.ZodIntersection<
      z.ZodObject<{ phase: z.ZodLiteral<'copying'> }>,
      z.ZodObject<{
        copied: z.ZodInt
        total: z.ZodInt
        step: z.ZodInt
        totalSteps: z.ZodInt
      }>
    >,
    z.ZodIntersection<
      z.ZodObject<{ phase: z.ZodLiteral<'status'> }>,
      z.ZodObject<{
        message: z.ZodString
        step: z.ZodInt
        totalSteps: z.ZodInt
      }>
    >,
    z.ZodObject<{ phase: z.ZodLiteral<'complete'> }>,
    z.ZodIntersection<
      z.ZodObject<{ phase: z.ZodLiteral<'error'> }>,
      z.ZodObject<{ message: z.ZodString }>
    >,
  ]
> = /* @__PURE__ */ z
  .union([
    z.intersection(
      object({ phase: z.literal('copying') }),
      object({
        copied: z.int(),
        total: z.int(),
        step: z.int(),
        totalSteps: z.int(),
      }),
    ),
    z.intersection(
      object({ phase: z.literal('status') }),
      object({ message: z.string(), step: z.int(), totalSteps: z.int() }),
    ),
    object({ phase: z.literal('complete') }),
    z.intersection(
      object({ phase: z.literal('error') }),
      object({ message: z.string() }),
    ),
  ])
  .meta({
    id: 'SetupEvent',
    description:
      'Legacy NDJSON adds Complete/Error; typed RPC carries completion in its terminal.',
  })
export const SniPortUse: z.ZodObject<{
  ports: z.ZodString
  hostnames: z.ZodArray<z.ZodString>
  devices: z.ZodArray<z.ZodString>
}> = /* @__PURE__ */ object({
  ports: z.string(),
  hostnames: z.array(z.string()),
  devices: z.array(z.string()),
}).meta({
  id: 'SniPortUse',
})
export const SpeedData: z.ZodObject<{
  up: z.ZodCodec<z.ZodNumber, z.ZodNullable<z.ZodNumber>>
  down: z.ZodCodec<z.ZodNumber, z.ZodNullable<z.ZodNumber>>
}> = /* @__PURE__ */ object({
  up: wire(z.number(), z.number().nullable()),
  down: wire(z.number(), z.number().nullable()),
}).meta({
  id: 'SpeedData',
})
export const SshKeyAddParams: z.ZodObject<{ key: z.ZodString }> =
  /* @__PURE__ */ object({ key: z.string() }).meta({
    id: 'SshKeyAddParams',
  })
export const SshKeyDeleteParams: z.ZodObject<{ fingerprint: z.ZodString }> =
  /* @__PURE__ */ object({ fingerprint: z.string() }).meta({
    id: 'SshKeyDeleteParams',
  })
export const SshKeyResponse: z.ZodObject<{
  algorithm: z.ZodString
  fingerprint: z.ZodString
  hostname: z.ZodString
}> = /* @__PURE__ */ object({
  algorithm: z.string(),
  fingerprint: z.string(),
  hostname: z.string(),
}).meta({
  id: 'SshKeyResponse',
})
export const SystemInfoResponse: z.ZodObject<{
  version: z.ZodString
  gitHash: z.ZodString
  language: z.ZodString
  date: z.ZodString
  theme: z.ZodString
  remoteAccess: z.ZodString
  timezone: z.ZodString
  /**
   * A StartWRT firmware image, which firmware updates and factory reset act on.
   */
  imageInstall: z.ZodBoolean
}> = /* @__PURE__ */ object({
  version: z.string(),
  gitHash: z.string(),
  language: z.string(),
  date: z.string(),
  theme: z.string(),
  remoteAccess: z.string(),
  timezone: z.string(),
  /**
   * A StartWRT firmware image, which firmware updates and factory reset act on.
   */
  imageInstall: z.boolean().meta({
    description:
      'A StartWRT firmware image, which firmware updates and factory reset act on.',
  }),
}).meta({
  id: 'SystemInfoResponse',
})
export const UpdateSystemParams: z.ZodObject<{
  registry: z.ZodDefault<z.ZodNullable<z.ZodString>>
  targetVersion: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  registry: z
    .string()
    .nullable()
    .default(() => null),
  targetVersion: z
    .string()
    .nullable()
    .default(() => null),
}).meta({
  id: 'UpdateSystemParams',
})
export const UpdateSystemRes: z.ZodObject<{
  target: z.ZodDefault<z.ZodNullable<z.ZodString>>
  progress: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  target: z
    .string()
    .nullable()
    .default(() => null),
  progress: z
    .string()
    .nullable()
    .default(() => null),
}).meta({
  id: 'UpdateSystemRes',
})
export const UsbPortStatus: z.ZodObject<{
  /**
   * A network device is plugged into the port.
   */
  present: z.ZodBoolean
  /**
   * A network device in the port has link.
   */
  active: z.ZodBoolean
}> = /* @__PURE__ */ object({
  /**
   * A network device is plugged into the port.
   */
  present: z.boolean().meta({
    description: 'A network device is plugged into the port.',
  }),
  /**
   * A network device in the port has link.
   */
  active: z.boolean().meta({
    description: 'A network device in the port has link.',
  }),
}).meta({
  id: 'UsbPortStatus',
})
export const VerifyPasswordParams: z.ZodObject<{ password: z.ZodString }> =
  /* @__PURE__ */ object({ password: z.string() }).meta({
    id: 'VerifyPasswordParams',
  })
export const VersionInfo: z.ZodObject<{
  version: z.ZodString
  releaseNotes: z.ZodString
}> = /* @__PURE__ */ object({
  version: z.string(),
  releaseNotes: z.string(),
}).meta({
  id: 'VersionInfo',
})

/**
 * VPN server configuration for set/create requests
 */
export const VpnServerConfig: z.ZodObject<{
  /**
   * Human-readable label for the VPN server
   */
  label: z.ZodString
  /**
   * Whether the VPN server is enabled (listening)
   */
  enabled: z.ZodBoolean
  /**
   * Listen port for WireGuard connections
   */
  listen_port: z.ZodInt
  /**
   * Public endpoint address for inbound client connections (hostname or IP)
   */
  endpoint: z.ZodString
  /**
   * Private key. If not provided, a new key will be generated.
   */
  private_key: z.ZodOptional<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  /**
   * Human-readable label for the VPN server
   */
  label: z.string().meta({
    description: 'Human-readable label for the VPN server',
  }),
  /**
   * Whether the VPN server is enabled (listening)
   */
  enabled: z.boolean().meta({
    description: 'Whether the VPN server is enabled (listening)',
  }),
  /**
   * Listen port for WireGuard connections
   */
  listen_port: z.int().meta({
    description: 'Listen port for WireGuard connections',
  }),
  /**
   * Public endpoint address for inbound client connections (hostname or IP)
   */
  endpoint: z.string().meta({
    description:
      'Public endpoint address for inbound client connections (hostname or IP)',
  }),
  /**
   * Private key. If not provided, a new key will be generated.
   */
  private_key: z.string().nullable().optional().meta({
    description: 'Private key. If not provided, a new key will be generated.',
  }),
}).meta({
  id: 'VpnServerConfig',
  description: 'VPN server configuration for set/create requests',
})

/**
 * Peer configuration for VPN server
 */
export const VpnServerPeer: z.ZodObject<{
  /**
   * Human-readable name for the peer
   */
  name: z.ZodString
  /**
   * Assigned IP address within the server's peer subnet (auto-allocated if not specified)
   */
  ip: z.ZodOptional<z.ZodNullable<z.ZodString>>
  /**
   * Public key. If not provided when adding a peer, a key pair will be generated.
   */
  public_key: z.ZodOptional<z.ZodNullable<z.ZodString>>
  /**
   * Pre-shared key (auto-generated if not provided)
   */
  preshared_key: z.ZodOptional<z.ZodNullable<z.ZodString>>
  /**
   * Route all traffic (LAN + WAN) through the tunnel. Default (false/absent) = split tunnel (LAN only).
   */
  route_all: z.ZodOptional<z.ZodNullable<z.ZodBoolean>>
  /**
   * May publish DNS records into the router's resolver. Default (false/absent) = denied.
   */
  allow_dns_injection: z.ZodOptional<z.ZodNullable<z.ZodBoolean>>
  /**
   * Listed only: the address sits in the profile's own subnet, from before peer
   * subnets. Reissuing the config moves it. Ignored on add.
   */
  legacy_address: z.ZodOptional<z.ZodNullable<z.ZodBoolean>>
}> = /* @__PURE__ */ object({
  /**
   * Human-readable name for the peer
   */
  name: z.string().meta({
    description: 'Human-readable name for the peer',
  }),
  /**
   * Assigned IP address within the server's peer subnet (auto-allocated if not specified)
   */
  ip: z.string().nullable().optional().meta({
    description:
      "Assigned IP address within the server's peer subnet (auto-allocated if not specified)",
  }),
  /**
   * Public key. If not provided when adding a peer, a key pair will be generated.
   */
  public_key: z.string().nullable().optional().meta({
    description:
      'Public key. If not provided when adding a peer, a key pair will be generated.',
  }),
  /**
   * Pre-shared key (auto-generated if not provided)
   */
  preshared_key: z.string().nullable().optional().meta({
    description: 'Pre-shared key (auto-generated if not provided)',
  }),
  /**
   * Route all traffic (LAN + WAN) through the tunnel. Default (false/absent) = split tunnel (LAN only).
   */
  route_all: z.boolean().nullable().optional().meta({
    description:
      'Route all traffic (LAN + WAN) through the tunnel. Default (false/absent) = split tunnel (LAN only).',
  }),
  /**
   * May publish DNS records into the router's resolver. Default (false/absent) = denied.
   */
  allow_dns_injection: z.boolean().nullable().optional().meta({
    description:
      "May publish DNS records into the router's resolver. Default (false/absent) = denied.",
  }),
  /**
   * Listed only: the address sits in the profile's own subnet, from before peer
   * subnets. Reissuing the config moves it. Ignored on add.
   */
  legacy_address: z.boolean().nullable().optional().meta({
    description:
      "Listed only: the address sits in the profile's own subnet, from before peer\nsubnets. Reissuing the config moves it. Ignored on add.",
  }),
}).meta({
  id: 'VpnServerPeer',
  description: 'Peer configuration for VPN server',
})
export const WanAccess: z.ZodUnion<
  readonly [
    z.ZodLiteral<'ALL'>,
    z.ZodLiteral<'NONE'>,
    z.ZodObject<{ whitelist: z.ZodArray<z.ZodString> }>,
    z.ZodObject<{ blacklist: z.ZodArray<z.ZodString> }>,
  ]
> = /* @__PURE__ */ z
  .union([
    z.literal('ALL'),
    z.literal('NONE'),
    object({ whitelist: z.array(z.string()) }),
    object({ blacklist: z.array(z.string()) }),
  ])
  .meta({
    id: 'WanAccess',
  })
export const WanIpv4Mode: z.ZodEnum<{
  dhcp: 'dhcp'
  static: 'static'
  pppoe: 'pppoe'
}> = /* @__PURE__ */ z.enum(['dhcp', 'static', 'pppoe']).meta({
  id: 'WanIpv4Mode',
})
export const WanIpv6Mode: z.ZodEnum<{
  disabled: 'disabled'
  slaac: 'slaac'
  dhcpv6: 'dhcpv6'
  static: 'static'
  '6rd': '6rd'
}> = /* @__PURE__ */ z
  .enum(['disabled', 'slaac', 'dhcpv6', 'static', '6rd'])
  .meta({
    id: 'WanIpv6Mode',
  })
export const WanOverlap: z.ZodObject<{
  profile: z.ZodString
  interface: z.ZodString
  subnet: z.ZodString
  wanNetwork: z.ZodString
  /**
   * The subnet is the profile's inbound VPN client subnet, not its LAN.
   */
  inboundVpn: z.ZodBoolean
}> = /* @__PURE__ */ object({
  profile: z.string(),
  interface: z.string(),
  subnet: z.string(),
  wanNetwork: z.string(),
  /**
   * The subnet is the profile's inbound VPN client subnet, not its LAN.
   */
  inboundVpn: z.boolean().meta({
    description:
      "The subnet is the profile's inbound VPN client subnet, not its LAN.",
  }),
}).meta({
  id: 'WanOverlap',
})
export const WifiRadio: z.ZodObject<{
  band: z.ZodString
  channel: z.ZodString
  /**
   * Channel width in MHz. Null when the radio's mode sets none; null on
   * `set` keeps the current width.
   */
  width: z.ZodDefault<z.ZodNullable<z.ZodInt>>
  enabled: z.ZodBoolean
  broadcast: z.ZodBoolean
}> = /* @__PURE__ */ object({
  band: z.string(),
  channel: z.string(),
  /**
   * Channel width in MHz. Null when the radio's mode sets none; null on
   * `set` keeps the current width.
   */
  width: z
    .int()
    .nullable()
    .default(() => null)
    .meta({
      description:
        "Channel width in MHz. Null when the radio's mode sets none; null on\n`set` keeps the current width.",
    }),
  enabled: z.boolean(),
  broadcast: z.boolean(),
}).meta({
  id: 'WifiRadio',
})
export const ActivityListResponse: z.ZodObject<{
  entries: z.ZodArray<typeof ActivityEntry>
  total: z.ZodInt
}> = /* @__PURE__ */ object({
  entries: z.array(ActivityEntry),
  total: z.int(),
}).meta({
  id: 'ActivityListResponse',
})
export const AddKeyParams: z.ZodObject<{
  key: typeof AnyVerifyingKey
  name: z.ZodDefault<z.ZodNullable<z.ZodString>>
  userAgent: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  key: AnyVerifyingKey,
  name: z
    .string()
    .nullable()
    .default(() => null),
  userAgent: z
    .string()
    .nullable()
    .default(() => null),
}).meta({
  id: 'AddKeyParams',
})
export const AdoptApplyRes: z.ZodObject<{
  lan: z.ZodDefault<z.ZodNullable<z.ZodString>>
  changes: z.ZodArray<typeof AdoptChange>
  warnings: z.ZodArray<z.ZodString>
}> = /* @__PURE__ */ object({
  lan: z
    .string()
    .nullable()
    .default(() => null),
  changes: z.array(AdoptChange),
  warnings: z.array(z.string()),
}).meta({
  id: 'AdoptApplyRes',
})
export const AdoptStatusRes: z.ZodObject<{
  /**
   * `apk`, or empty when unstamped.
   */
  mode: z.ZodString
  adopted: z.ZodBoolean
  /**
   * The daemon is serving the opt-in screen.
   */
  guest: z.ZodBoolean
  currentLan: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * The LAN address once every remediable conflict is resolved.
   */
  lan: z.ZodDefault<z.ZodNullable<z.ZodString>>
  changes: z.ZodArray<typeof AdoptChange>
  warnings: z.ZodArray<z.ZodString>
  conflicts: z.ZodArray<typeof Conflict>
  /**
   * A conflict has no remedy; apply refuses regardless.
   */
  blocked: z.ZodBoolean
  /**
   * Names this preview for `adopt.apply`.
   */
  plan: z.ZodString
}> = /* @__PURE__ */ object({
  /**
   * `apk`, or empty when unstamped.
   */
  mode: z.string().meta({
    description: '`apk`, or empty when unstamped.',
  }),
  adopted: z.boolean(),
  /**
   * The daemon is serving the opt-in screen.
   */
  guest: z.boolean().meta({
    description: 'The daemon is serving the opt-in screen.',
  }),
  currentLan: z
    .string()
    .nullable()
    .default(() => null),
  /**
   * The LAN address once every remediable conflict is resolved.
   */
  lan: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description:
        'The LAN address once every remediable conflict is resolved.',
    }),
  changes: z.array(AdoptChange),
  warnings: z.array(z.string()),
  conflicts: z.array(Conflict),
  /**
   * A conflict has no remedy; apply refuses regardless.
   */
  blocked: z.boolean().meta({
    description: 'A conflict has no remedy; apply refuses regardless.',
  }),
  /**
   * Names this preview for `adopt.apply`.
   */
  plan: z.string().meta({
    description: 'Names this preview for `adopt.apply`.',
  }),
}).meta({
  id: 'AdoptStatusRes',
})

/**
 * Enrolled sign-ins indexed by canonical DER64 SPKI.
 */
export const AuthKeys: z.ZodRecord<z.ZodString, typeof Session> =
  /* @__PURE__ */ z.record(z.string(), Session).meta({
    id: 'AuthKeys',
    description: 'Enrolled sign-ins indexed by canonical DER64 SPKI.',
  })
export const BackupCreateRes: z.ZodObject<{
  guid: typeof Guid
  filename: z.ZodString
}> = /* @__PURE__ */ object({ guid: Guid, filename: z.string() }).meta({
  id: 'BackupCreateRes',
})
export const BackupRestoreRes: z.ZodObject<{ upload: typeof Guid }> =
  /* @__PURE__ */ object({ upload: Guid }).meta({
    id: 'BackupRestoreRes',
  })
export const BandChannels: z.ZodObject<{
  channels: z.ZodArray<typeof ApChannel>
  /**
   * Widths automatic channel selection can serve without radar-detection channels.
   */
  autoWidths: z.ZodArray<z.ZodInt>
}> = /* @__PURE__ */ object({
  channels: z.array(ApChannel),
  /**
   * Widths automatic channel selection can serve without radar-detection channels.
   */
  autoWidths: z.array(z.int()).meta({
    description:
      'Widths automatic channel selection can serve without radar-detection channels.',
  }),
}).meta({
  id: 'BandChannels',
})
export const BlackoutWindows: z.ZodObject<{
  windows: z.ZodArray<typeof BlackoutWindow>
}> = /* @__PURE__ */ object({ windows: z.array(BlackoutWindow) }).meta({
  id: 'BlackoutWindows',
})
export const ConfigFinding: z.ZodObject<{
  /**
   * Pages that cannot represent it.
   */
  views: z.ZodArray<typeof ConfigView>
  /**
   * The file's name under `/etc/config`.
   */
  config: z.ZodString
  /**
   * One-based.
   */
  line: z.ZodDefault<z.ZodNullable<z.ZodInt>>
  section: z.ZodDefault<z.ZodNullable<z.ZodString>>
  sectionType: z.ZodDefault<z.ZodNullable<z.ZodString>>
  option: z.ZodDefault<z.ZodNullable<z.ZodString>>
  found: z.ZodDefault<z.ZodNullable<z.ZodString>>
  problem: typeof ConfigProblem
  /**
   * Shown beside the page's settings rather than in their place.
   */
  notice: z.ZodBoolean
  /**
   * The parser's explanation, in English.
   */
  detail: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  /**
   * Pages that cannot represent it.
   */
  views: z.array(ConfigView).meta({
    description: 'Pages that cannot represent it.',
  }),
  /**
   * The file's name under `/etc/config`.
   */
  config: z.string().meta({
    description: "The file's name under `/etc/config`.",
  }),
  /**
   * One-based.
   */
  line: z
    .int()
    .nullable()
    .default(() => null)
    .meta({
      description: 'One-based.',
    }),
  section: z
    .string()
    .nullable()
    .default(() => null),
  sectionType: z
    .string()
    .nullable()
    .default(() => null),
  option: z
    .string()
    .nullable()
    .default(() => null),
  found: z
    .string()
    .nullable()
    .default(() => null),
  problem: ConfigProblem,
  /**
   * Shown beside the page's settings rather than in their place.
   */
  notice: z.boolean().meta({
    description: "Shown beside the page's settings rather than in their place.",
  }),
  /**
   * The parser's explanation, in English.
   */
  detail: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description: "The parser's explanation, in English.",
    }),
}).meta({
  id: 'ConfigFinding',
})
export const DataUsageReq: z.ZodObject<{
  mac: z.ZodString
  period: typeof DataUsagePeriod
}> = /* @__PURE__ */ object({ mac: z.string(), period: DataUsagePeriod }).meta({
  id: 'DataUsageReq',
})
export const Device: z.ZodObject<{
  mac: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * Fully-resolved display name: UCI static name → live DHCP hostname →
   * remembered hostname (cache) → `device-<mac>` placeholder.
   */
  name: z.ZodString
  /**
   * The UCI static name; `None` when `name` is resolved from elsewhere.
   * What the rename form edits.
   */
  custom_name: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * Raw DHCP lease hostname (may be "*").
   */
  hostname: z.ZodDefault<z.ZodNullable<z.ZodString>>
  status: typeof DeviceStatus
  connection: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * The reservation DHCP applies, otherwise the live address.
   */
  ipv4: z.ZodDefault<z.ZodNullable<z.ZodString>>
  ipv6: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * `ipv4` is a reservation DHCP applies.
   */
  ipv4_static: z.ZodBoolean
  /**
   * Every IPv4 reservation, at most one per profile.
   */
  ipv4_reservations: z.ZodArray<typeof Ipv4Reservation>
  /**
   * The router's address on the device's profile, with its prefix length.
   */
  profile_network: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * Whether this device may auto-create port forwards via PCP/UPnP on the
   * profile it is on (default off; set via `devices set-auto-forward`).
   * False on a profile whose WAN Access is None.
   */
  allow_auto_port_forward: z.ZodBoolean
  /**
   * External ports or ranges (`443`, `5000-5009`) the router refused to
   * open for this device for lack of that permission in the last half hour.
   */
  auto_port_forward_requests: z.ZodArray<z.ZodString>
  /**
   * Whether this device may publish DNS records into the router's resolver
   * from the profile it is on (`devices set-dns-injection`;
   * `vpn-server peer-set-dns-injection` for a VPN peer).
   */
  allow_dns_injection: z.ZodBoolean
  /**
   * Whether the router refused this device's DNS records for lack of that
   * permission in the last half hour.
   */
  dns_injection_requested: z.ZodBoolean
  /**
   * Whether the router forwards this device's IPv6 router advertisements
   * to the rest of the profile it is on (`devices set-router-advertisements`).
   * Always false for a VPN peer.
   */
  allow_router_advertisements: z.ZodBoolean
  security_profile: z.ZodDefault<z.ZodNullable<z.ZodString>>
  speed: z.ZodDefault<z.ZodNullable<typeof SpeedData>>
  data_usage: z.ZodDefault<
    z.ZodNullable<z.ZodCodec<z.ZodNumber, z.ZodNullable<z.ZodNumber>>>
  >
}> = /* @__PURE__ */ object({
  mac: z
    .string()
    .nullable()
    .default(() => null),
  /**
   * Fully-resolved display name: UCI static name → live DHCP hostname →
   * remembered hostname (cache) → `device-<mac>` placeholder.
   */
  name: z.string().meta({
    description:
      'Fully-resolved display name: UCI static name → live DHCP hostname →\nremembered hostname (cache) → `device-<mac>` placeholder.',
  }),
  /**
   * The UCI static name; `None` when `name` is resolved from elsewhere.
   * What the rename form edits.
   */
  custom_name: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description:
        'The UCI static name; `None` when `name` is resolved from elsewhere.\nWhat the rename form edits.',
    }),
  /**
   * Raw DHCP lease hostname (may be "*").
   */
  hostname: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description: 'Raw DHCP lease hostname (may be "*").',
    }),
  status: DeviceStatus,
  connection: z
    .string()
    .nullable()
    .default(() => null),
  /**
   * The reservation DHCP applies, otherwise the live address.
   */
  ipv4: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description: 'The reservation DHCP applies, otherwise the live address.',
    }),
  ipv6: z
    .string()
    .nullable()
    .default(() => null),
  /**
   * `ipv4` is a reservation DHCP applies.
   */
  ipv4_static: z.boolean().meta({
    description: '`ipv4` is a reservation DHCP applies.',
  }),
  /**
   * Every IPv4 reservation, at most one per profile.
   */
  ipv4_reservations: z.array(Ipv4Reservation).meta({
    description: 'Every IPv4 reservation, at most one per profile.',
  }),
  /**
   * The router's address on the device's profile, with its prefix length.
   */
  profile_network: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description:
        "The router's address on the device's profile, with its prefix length.",
    }),
  /**
   * Whether this device may auto-create port forwards via PCP/UPnP on the
   * profile it is on (default off; set via `devices set-auto-forward`).
   * False on a profile whose WAN Access is None.
   */
  allow_auto_port_forward: z.boolean().meta({
    description:
      'Whether this device may auto-create port forwards via PCP/UPnP on the\nprofile it is on (default off; set via `devices set-auto-forward`).\nFalse on a profile whose WAN Access is None.',
  }),
  /**
   * External ports or ranges (`443`, `5000-5009`) the router refused to
   * open for this device for lack of that permission in the last half hour.
   */
  auto_port_forward_requests: z.array(z.string()).meta({
    description:
      'External ports or ranges (`443`, `5000-5009`) the router refused to\nopen for this device for lack of that permission in the last half hour.',
  }),
  /**
   * Whether this device may publish DNS records into the router's resolver
   * from the profile it is on (`devices set-dns-injection`;
   * `vpn-server peer-set-dns-injection` for a VPN peer).
   */
  allow_dns_injection: z.boolean().meta({
    description:
      "Whether this device may publish DNS records into the router's resolver\nfrom the profile it is on (`devices set-dns-injection`;\n`vpn-server peer-set-dns-injection` for a VPN peer).",
  }),
  /**
   * Whether the router refused this device's DNS records for lack of that
   * permission in the last half hour.
   */
  dns_injection_requested: z.boolean().meta({
    description:
      "Whether the router refused this device's DNS records for lack of that\npermission in the last half hour.",
  }),
  /**
   * Whether the router forwards this device's IPv6 router advertisements
   * to the rest of the profile it is on (`devices set-router-advertisements`).
   * Always false for a VPN peer.
   */
  allow_router_advertisements: z.boolean().meta({
    description:
      "Whether the router forwards this device's IPv6 router advertisements\nto the rest of the profile it is on (`devices set-router-advertisements`).\nAlways false for a VPN peer.",
  }),
  security_profile: z
    .string()
    .nullable()
    .default(() => null),
  speed: SpeedData.nullable().default(() => null),
  data_usage: wire(z.number(), z.number().nullable())
    .nullable()
    .default(() => null),
}).meta({
  id: 'Device',
})
export const DiagnosticsCreateRes: z.ZodObject<{
  guid: typeof Guid
  filename: z.ZodString
}> = /* @__PURE__ */ object({ guid: Guid, filename: z.string() }).meta({
  id: 'DiagnosticsCreateRes',
})
export const DirEntry: z.ZodObject<{
  name: z.ZodString
  size: z.ZodInt
  blocks: z.ZodInt
  io_block: z.ZodInt
  file_type: typeof FileType
  device: z.ZodInt
  inode: z.ZodInt
  links: z.ZodInt
  mode: z.ZodInt
  uid: z.ZodInt
  gid: z.ZodInt
  access: z.ZodString
  modify: z.ZodString
  change: z.ZodString
}> = /* @__PURE__ */ object({
  name: z.string(),
  size: z.int(),
  blocks: z.int(),
  io_block: z.int(),
  file_type: FileType,
  device: z.int(),
  inode: z.int(),
  links: z.int(),
  mode: z.int(),
  uid: z.int(),
  gid: z.int(),
  access: z.string(),
  modify: z.string(),
  change: z.string(),
}).meta({
  id: 'DirEntry',
})

/**
 * One upstream server of a DNS list.
 */
export const DnsListServer: z.ZodObject<{
  transport: typeof DnsTransport
  address: z.ZodString
  /**
   * Name that a DoT or DoH server's certificate must carry. Unset, the certificate must carry the address.
   */
  name: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * DoH request path. Unset is `/dns-query`.
   */
  path: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * `sdns://` stamp of a DNSCrypt server, whose address it sets.
   */
  stamp: z.ZodDefault<z.ZodNullable<z.ZodString>>
  relayMode: z.ZodCodec<z.ZodOptional<typeof DnsRelayMode>, typeof DnsRelayMode>
  /**
   * Relay stamps used when `relay_mode` is `chosen`.
   */
  relays: z.ZodDefault<z.ZodArray<z.ZodString>>
  timeoutMs: z.ZodInt
  enabled: z.ZodBoolean
}> = /* @__PURE__ */ object({
  transport: DnsTransport,
  address: z.string(),
  /**
   * Name that a DoT or DoH server's certificate must carry. Unset, the certificate must carry the address.
   */
  name: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description:
        "Name that a DoT or DoH server's certificate must carry. Unset, the certificate must carry the address.",
    }),
  /**
   * DoH request path. Unset is `/dns-query`.
   */
  path: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description: 'DoH request path. Unset is `/dns-query`.',
    }),
  /**
   * `sdns://` stamp of a DNSCrypt server, whose address it sets.
   */
  stamp: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description:
        '`sdns://` stamp of a DNSCrypt server, whose address it sets.',
    }),
  relayMode: wire(DnsRelayMode.optional(), DnsRelayMode),
  /**
   * Relay stamps used when `relay_mode` is `chosen`.
   */
  relays: z
    .array(z.string())
    .default(() => [])
    .meta({
      description: 'Relay stamps used when `relay_mode` is `chosen`.',
    }),
  timeoutMs: z.int(),
  enabled: z.boolean(),
}).meta({
  id: 'DnsListServer',
  description: 'One upstream server of a DNS list.',
})
export const DnscryptPresets: z.ZodObject<{
  resolvers: z.ZodArray<typeof DnscryptPreset>
  relays: z.ZodArray<typeof DnscryptPreset>
}> = /* @__PURE__ */ object({
  resolvers: z.array(DnscryptPreset),
  relays: z.array(DnscryptPreset),
}).meta({
  id: 'DnscryptPresets',
})
export const EditArgs: z.ZodObject<{
  get: typeof ProfileIdOpt
  create: z.ZodBoolean
}> = /* @__PURE__ */ object({ get: ProfileIdOpt, create: z.boolean() }).meta({
  id: 'EditArgs',
})
export const EthernetInfo: z.ZodIntersection<
  z.ZodObject<{
    /**
     * The USB ports among `ports`.
     */
    usb_ports: z.ZodRecord<z.ZodString, typeof UsbPortStatus>
  }>,
  z.ZodObject<{
    wan_ipv6: z.ZodBoolean
    wan_port: z.ZodDefault<z.ZodNullable<z.ZodString>>
    ports: z.ZodRecord<
      z.ZodString,
      z.ZodObject<{
        profile: z.ZodDefault<z.ZodNullable<typeof ProfileId>>
        /**
         * Tagged into every profile's VLAN for a managed switch behind it; has no profile of its own.
         */
        trunk: z.ZodDefault<z.ZodBoolean>
      }>
    >
  }>
> = /* @__PURE__ */ z
  .intersection(
    object({
      /**
       * The USB ports among `ports`.
       */
      usb_ports: z.record(z.string(), UsbPortStatus).meta({
        description: 'The USB ports among `ports`.',
      }),
    }),
    object({
      wan_ipv6: z.boolean(),
      wan_port: z
        .string()
        .nullable()
        .default(() => null),
      ports: z.record(
        z.string(),
        object({
          profile: ProfileId.nullable().default(() => null),
          /**
           * Tagged into every profile's VLAN for a managed switch behind it; has no profile of its own.
           */
          trunk: z
            .boolean()
            .default(() => false)
            .meta({
              description:
                "Tagged into every profile's VLAN for a managed switch behind it; has no profile of its own.",
            }),
        }),
      ),
    }),
  )
  .meta({
    id: 'EthernetInfo',
  })

/**
 * `ethernet.set` request: the desired port layout. With `preview`, nothing is
 * applied and the result lists the devices that keep settings for the profile
 * a reassigned port leaves.
 */
export const EthernetSetRequest: z.ZodIntersection<
  z.ZodObject<{ preview: z.ZodDefault<z.ZodBoolean> }>,
  z.ZodObject<{
    wan_ipv6: z.ZodBoolean
    wan_port: z.ZodDefault<z.ZodNullable<z.ZodString>>
    ports: z.ZodRecord<
      z.ZodString,
      z.ZodObject<{
        profile: z.ZodDefault<z.ZodNullable<typeof ProfileIdOpt>>
        /**
         * Tagged into every profile's VLAN for a managed switch behind it; has no profile of its own.
         */
        trunk: z.ZodDefault<z.ZodBoolean>
      }>
    >
  }>
> = /* @__PURE__ */ z
  .intersection(
    object({ preview: z.boolean().default(() => false) }),
    object({
      wan_ipv6: z.boolean(),
      wan_port: z
        .string()
        .nullable()
        .default(() => null),
      ports: z.record(
        z.string(),
        object({
          profile: ProfileIdOpt.nullable().default(() => null),
          /**
           * Tagged into every profile's VLAN for a managed switch behind it; has no profile of its own.
           */
          trunk: z
            .boolean()
            .default(() => false)
            .meta({
              description:
                "Tagged into every profile's VLAN for a managed switch behind it; has no profile of its own.",
            }),
        }),
      ),
    }),
  )
  .meta({
    id: 'EthernetSetRequest',
    description:
      '`ethernet.set` request: the desired port layout. With `preview`, nothing is\napplied and the result lists the devices that keep settings for the profile\na reassigned port leaves.',
  })
export const EthernetSetResult: z.ZodObject<{
  /**
   * Filled by a preview only.
   */
  leaving_profile: z.ZodArray<typeof DeviceLeavingProfile>
}> = /* @__PURE__ */ object({
  /**
   * Filled by a preview only.
   */
  leaving_profile: z.array(DeviceLeavingProfile).meta({
    description: 'Filled by a preview only.',
  }),
}).meta({
  id: 'EthernetSetResult',
})
export const FollowLogsRes: z.ZodObject<{
  /**
   * Streams each new [`LogEntry`] as JSON from `/rpc/v2/{guid}`.
   * Null when the entries arrive on the request's response stream.
   */
  guid: z.ZodDefault<z.ZodNullable<typeof Guid>>
}> = /* @__PURE__ */ object({
  /**
   * Streams each new [`LogEntry`] as JSON from `/rpc/v2/{guid}`.
   * Null when the entries arrive on the request's response stream.
   */
  guid: Guid.nullable()
    .default(() => null)
    .meta({
      description:
        "Streams each new [`LogEntry`] as JSON from `/rpc/v2/{guid}`.\nNull when the entries arrive on the request's response stream.",
    }),
}).meta({
  id: 'FollowLogsRes',
})
export const LoginParams: z.ZodObject<{
  password: z.ZodString
  /**
   * The PEM-encoded public key to enroll on a successful login. The login
   * request itself is signed with the matching secret key, so enrollment
   * proves possession.
   */
  pubkey: typeof AnyVerifyingKey
  /**
   * Enroll in memory only, never persisted (kiosk mode, which re-enrolls
   * on every browser restart and would otherwise accumulate keys).
   */
  ephemeral: z.ZodDefault<z.ZodBoolean>
}> = /* @__PURE__ */ object({
  password: z.string(),
  /**
   * The PEM-encoded public key to enroll on a successful login. The login
   * request itself is signed with the matching secret key, so enrollment
   * proves possession.
   */
  pubkey: AnyVerifyingKey.meta({
    description:
      'The PEM-encoded public key to enroll on a successful login. The login\nrequest itself is signed with the matching secret key, so enrollment\nproves possession.',
  }),
  /**
   * Enroll in memory only, never persisted (kiosk mode, which re-enrolls
   * on every browser restart and would otherwise accumulate keys).
   */
  ephemeral: z
    .boolean()
    .default(() => false)
    .meta({
      description:
        'Enroll in memory only, never persisted (kiosk mode, which re-enrolls\non every browser restart and would otherwise accumulate keys).',
    }),
}).meta({
  id: 'LoginParams',
})
export const LogsResponse: z.ZodObject<{
  entries: z.ZodArray<typeof LogEntry>
}> = /* @__PURE__ */ object({ entries: z.array(LogEntry) }).meta({
  id: 'LogsResponse',
})
export const PasswordType: z.ZodUnion<
  readonly [typeof EncryptedWire, z.ZodString]
> = /* @__PURE__ */ z.union([EncryptedWire, z.string()]).meta({
  id: 'PasswordType',
})
export const PeerAddArgs: z.ZodObject<{
  /**
   * Profile interface name (e.g., "lan", "guest")
   */
  profile: z.ZodString
  /**
   * Peer configuration
   */
  peer: typeof VpnServerPeer
}> = /* @__PURE__ */ object({
  /**
   * Profile interface name (e.g., "lan", "guest")
   */
  profile: z.string().meta({
    description: 'Profile interface name (e.g., "lan", "guest")',
  }),
  /**
   * Peer configuration
   */
  peer: VpnServerPeer.meta({
    description: 'Peer configuration',
  }),
}).meta({
  id: 'PeerAddArgs',
})

/**
 * `profiles.delete` request. With `preview`, nothing is deleted.
 */
export const ProfileDeleteRequest: z.ZodIntersection<
  z.ZodObject<{ preview: z.ZodDefault<z.ZodBoolean> }>,
  typeof ProfileIdOpt
> = /* @__PURE__ */ z
  .intersection(
    object({ preview: z.boolean().default(() => false) }),
    ProfileIdOpt,
  )
  .meta({
    id: 'ProfileDeleteRequest',
    description:
      '`profiles.delete` request. With `preview`, nothing is deleted.',
  })

/**
 * The reservations and published ports deleted with the profile.
 */
export const ProfileDeleteResult: z.ZodObject<{
  reservations: z.ZodArray<typeof DeletedReservation>
  published_ports: z.ZodArray<typeof DeletedPublishedPort>
}> = /* @__PURE__ */ object({
  reservations: z.array(DeletedReservation),
  published_ports: z.array(DeletedPublishedPort),
}).meta({
  id: 'ProfileDeleteResult',
  description: 'The reservations and published ports deleted with the profile.',
})

/**
 * Progress state for a single phase or overall operation.
 * Wire-compatible with start-os's `Progress` (serialized as untagged).
 */
export const Progress: z.ZodUnion<
  readonly [
    z.ZodNull,
    z.ZodBoolean,
    z.ZodObject<{
      done: z.ZodInt
      total: z.ZodDefault<z.ZodNullable<z.ZodInt>>
      units: z.ZodDefault<z.ZodNullable<typeof ProgressUnits>>
    }>,
  ]
> = /* @__PURE__ */ z
  .union([
    z.null().meta({
      description: 'Not started yet — serializes as `null`',
    }),
    z.boolean().meta({
      description:
        'Complete — serializes as `true` (success) or `false` (failure)',
    }),
    object({
      done: z.int(),
      total: z
        .int()
        .nullable()
        .default(() => null),
      units: ProgressUnits.nullable().default(() => null),
    }).meta({
      description: 'In progress',
    }),
  ])
  .meta({
    id: 'Progress',
    description:
      "Progress state for a single phase or overall operation.\nWire-compatible with start-os's `Progress` (serialized as untagged).",
  })
export const PublishedPort: z.ZodObject<{
  id: z.ZodString
  enabled: z.ZodBoolean
  label: z.ZodString
  device_mac: z.ZodString
  ports: z.ZodString
  protocol: typeof Protocol
  ipv4: z.ZodBoolean
  ipv6: z.ZodBoolean
  ipv4_public_port: z.ZodDefault<z.ZodNullable<z.ZodString>>
  source: z.ZodString
  /**
   * Whether WAN collision confirmation remains active.
   */
  override_wan_ports: z.ZodBoolean
  status: typeof PublishedPortStatus
  status_reason: z.ZodDefault<z.ZodNullable<z.ZodString>>
  device_name: z.ZodDefault<z.ZodNullable<z.ZodString>>
  device_ipv4: z.ZodDefault<z.ZodNullable<z.ZodString>>
  device_ipv6: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  id: z.string(),
  enabled: z.boolean(),
  label: z.string(),
  device_mac: z.string(),
  ports: z.string(),
  protocol: Protocol,
  ipv4: z.boolean(),
  ipv6: z.boolean(),
  ipv4_public_port: z
    .string()
    .nullable()
    .default(() => null),
  source: z.string(),
  /**
   * Whether WAN collision confirmation remains active.
   */
  override_wan_ports: z.boolean().meta({
    description: 'Whether WAN collision confirmation remains active.',
  }),
  status: PublishedPortStatus,
  status_reason: z
    .string()
    .nullable()
    .default(() => null),
  device_name: z
    .string()
    .nullable()
    .default(() => null),
  device_ipv4: z
    .string()
    .nullable()
    .default(() => null),
  device_ipv6: z
    .string()
    .nullable()
    .default(() => null),
}).meta({
  id: 'PublishedPort',
})
export const PublishedPortInput: z.ZodObject<{
  id: z.ZodString
  enabled: z.ZodBoolean
  label: z.ZodString
  device_mac: z.ZodString
  ports: z.ZodString
  protocol: typeof Protocol
  ipv4: z.ZodBoolean
  ipv6: z.ZodBoolean
  ipv4_public_port: z.ZodDefault<z.ZodNullable<z.ZodString>>
  source: z.ZodString
  /**
   * Confirms an enabled IPv4 WAN collision.
   */
  override_wan_ports: z.ZodDefault<z.ZodBoolean>
}> = /* @__PURE__ */ object({
  id: z.string(),
  enabled: z.boolean(),
  label: z.string(),
  device_mac: z.string(),
  ports: z.string(),
  protocol: Protocol,
  ipv4: z.boolean(),
  ipv6: z.boolean(),
  ipv4_public_port: z
    .string()
    .nullable()
    .default(() => null),
  source: z.string(),
  /**
   * Confirms an enabled IPv4 WAN collision.
   */
  override_wan_ports: z
    .boolean()
    .default(() => false)
    .meta({
      description: 'Confirms an enabled IPv4 WAN collision.',
    }),
}).meta({
  id: 'PublishedPortInput',
})
export const RemoveKeyParams: z.ZodObject<{
  keys: z.ZodArray<typeof AnyVerifyingKey>
}> = /* @__PURE__ */ object({ keys: z.array(AnyVerifyingKey) }).meta({
  id: 'RemoveKeyParams',
})
export const ScheduleWindows: z.ZodObject<{
  interface: z.ZodString
  windows: z.ZodArray<typeof ScheduleWindow>
}> = /* @__PURE__ */ object({
  interface: z.string(),
  windows: z.array(ScheduleWindow),
}).meta({
  id: 'ScheduleWindows',
})
export const SetArgs: z.ZodObject<{
  /**
   * Profile interface name (e.g., "lan", "guest")
   */
  profile: z.ZodString
  /**
   * VPN server configuration
   */
  config: typeof VpnServerConfig
}> = /* @__PURE__ */ object({
  /**
   * Profile interface name (e.g., "lan", "guest")
   */
  profile: z.string().meta({
    description: 'Profile interface name (e.g., "lan", "guest")',
  }),
  /**
   * VPN server configuration
   */
  config: VpnServerConfig.meta({
    description: 'VPN server configuration',
  }),
}).meta({
  id: 'SetArgs',
})
export const SetupStatusRes: z.ZodObject<{
  setupMode: z.ZodBoolean
  disk: typeof DiskState
  /**
   * Served before login, which guest routing needs.
   */
  guest: z.ZodBoolean
}> = /* @__PURE__ */ object({
  setupMode: z.boolean(),
  disk: DiskState,
  /**
   * Served before login, which guest routing needs.
   */
  guest: z.boolean().meta({
    description: 'Served before login, which guest routing needs.',
  }),
}).meta({
  id: 'SetupStatusRes',
})
export const UciFile: z.ZodObject<{
  sections: z.ZodArray<typeof Section>
  modified: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  sections: z.array(Section),
  modified: z
    .string()
    .nullable()
    .default(() => null),
}).meta({
  id: 'UciFile',
})

/**
 * VPN server configuration returned by list (excludes sensitive data)
 */
export const VpnServer: z.ZodObject<{
  /**
   * Profile interface name this VPN server is associated with (e.g., "lan", "guest")
   */
  profile: z.ZodString
  /**
   * Human-readable label for the VPN server
   */
  label: z.ZodString
  /**
   * Whether the VPN server is enabled (listening)
   */
  enabled: z.ZodBoolean
  /**
   * Listen port for WireGuard connections
   */
  listen_port: z.ZodInt
  /**
   * Public endpoint address for inbound client connections (hostname or IP)
   */
  endpoint: z.ZodString
  /**
   * Server's public key
   */
  public_key: z.ZodString
  /**
   * The router's address in the peer subnet; without one, its address in the profile's subnet
   */
  server_address: z.ZodString
  /**
   * The `/24` new peers are addressed from. Absent until the server is created or gains a peer.
   */
  peer_subnet: z.ZodOptional<z.ZodNullable<z.ZodString>>
  /**
   * Connected peers
   */
  peers: z.ZodArray<typeof VpnServerPeer>
}> = /* @__PURE__ */ object({
  /**
   * Profile interface name this VPN server is associated with (e.g., "lan", "guest")
   */
  profile: z.string().meta({
    description:
      'Profile interface name this VPN server is associated with (e.g., "lan", "guest")',
  }),
  /**
   * Human-readable label for the VPN server
   */
  label: z.string().meta({
    description: 'Human-readable label for the VPN server',
  }),
  /**
   * Whether the VPN server is enabled (listening)
   */
  enabled: z.boolean().meta({
    description: 'Whether the VPN server is enabled (listening)',
  }),
  /**
   * Listen port for WireGuard connections
   */
  listen_port: z.int().meta({
    description: 'Listen port for WireGuard connections',
  }),
  /**
   * Public endpoint address for inbound client connections (hostname or IP)
   */
  endpoint: z.string().meta({
    description:
      'Public endpoint address for inbound client connections (hostname or IP)',
  }),
  /**
   * Server's public key
   */
  public_key: z.string().meta({
    description: "Server's public key",
  }),
  /**
   * The router's address in the peer subnet; without one, its address in the profile's subnet
   */
  server_address: z.string().meta({
    description:
      "The router's address in the peer subnet; without one, its address in the profile's subnet",
  }),
  /**
   * The `/24` new peers are addressed from. Absent until the server is created or gains a peer.
   */
  peer_subnet: z.string().nullable().optional().meta({
    description:
      'The `/24` new peers are addressed from. Absent until the server is created or gains a peer.',
  }),
  /**
   * Connected peers
   */
  peers: z.array(VpnServerPeer).meta({
    description: 'Connected peers',
  }),
}).meta({
  id: 'VpnServer',
  description:
    'VPN server configuration returned by list (excludes sensitive data)',
})
export const WanDdnsResponse: z.ZodObject<{
  enabled: z.ZodBoolean
  provider: typeof DdnsProvider
  hostname: z.ZodDefault<z.ZodNullable<z.ZodString>>
  username: z.ZodDefault<z.ZodNullable<z.ZodString>>
  password: z.ZodDefault<z.ZodNullable<z.ZodString>>
  token: z.ZodDefault<z.ZodNullable<z.ZodString>>
  zone: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  enabled: z.boolean(),
  provider: DdnsProvider,
  hostname: z
    .string()
    .nullable()
    .default(() => null),
  username: z
    .string()
    .nullable()
    .default(() => null),
  password: z
    .string()
    .nullable()
    .default(() => null),
  token: z
    .string()
    .nullable()
    .default(() => null),
  zone: z
    .string()
    .nullable()
    .default(() => null),
}).meta({
  id: 'WanDdnsResponse',
})
export const WanDdnsSetRequest: z.ZodObject<{
  enabled: z.ZodBoolean
  provider: typeof DdnsProvider
  hostname: z.ZodDefault<z.ZodNullable<z.ZodString>>
  username: z.ZodDefault<z.ZodNullable<z.ZodString>>
  password: z.ZodDefault<z.ZodNullable<z.ZodString>>
  token: z.ZodDefault<z.ZodNullable<z.ZodString>>
  zone: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  enabled: z.boolean(),
  provider: DdnsProvider,
  hostname: z
    .string()
    .nullable()
    .default(() => null),
  username: z
    .string()
    .nullable()
    .default(() => null),
  password: z
    .string()
    .nullable()
    .default(() => null),
  token: z
    .string()
    .nullable()
    .default(() => null),
  zone: z
    .string()
    .nullable()
    .default(() => null),
}).meta({
  id: 'WanDdnsSetRequest',
})
export const WanIpv4Response: z.ZodObject<{
  mode: typeof WanIpv4Mode
  assigned_ip: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * Whether the WAN port has link. A failed read reports link.
   */
  carrier: z.ZodBoolean
  address: z.ZodDefault<z.ZodNullable<z.ZodString>>
  netmask: z.ZodDefault<z.ZodNullable<z.ZodString>>
  gateway: z.ZodDefault<z.ZodNullable<z.ZodString>>
  username: z.ZodDefault<z.ZodNullable<z.ZodString>>
  password: z.ZodDefault<z.ZodNullable<z.ZodString>>
  device: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  mode: WanIpv4Mode,
  assigned_ip: z
    .string()
    .nullable()
    .default(() => null),
  /**
   * Whether the WAN port has link. A failed read reports link.
   */
  carrier: z.boolean().meta({
    description: 'Whether the WAN port has link. A failed read reports link.',
  }),
  address: z
    .string()
    .nullable()
    .default(() => null),
  netmask: z
    .string()
    .nullable()
    .default(() => null),
  gateway: z
    .string()
    .nullable()
    .default(() => null),
  username: z
    .string()
    .nullable()
    .default(() => null),
  password: z
    .string()
    .nullable()
    .default(() => null),
  device: z
    .string()
    .nullable()
    .default(() => null),
}).meta({
  id: 'WanIpv4Response',
})
export const WanIpv4SetRequest: z.ZodObject<{
  mode: typeof WanIpv4Mode
  address: z.ZodDefault<z.ZodNullable<z.ZodString>>
  netmask: z.ZodDefault<z.ZodNullable<z.ZodString>>
  gateway: z.ZodDefault<z.ZodNullable<z.ZodString>>
  username: z.ZodDefault<z.ZodNullable<z.ZodString>>
  password: z.ZodDefault<z.ZodNullable<z.ZodString>>
  device: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  mode: WanIpv4Mode,
  address: z
    .string()
    .nullable()
    .default(() => null),
  netmask: z
    .string()
    .nullable()
    .default(() => null),
  gateway: z
    .string()
    .nullable()
    .default(() => null),
  username: z
    .string()
    .nullable()
    .default(() => null),
  password: z
    .string()
    .nullable()
    .default(() => null),
  device: z
    .string()
    .nullable()
    .default(() => null),
}).meta({
  id: 'WanIpv4SetRequest',
})
export const WanIpv6Response: z.ZodObject<{
  mode: typeof WanIpv6Mode
  address: z.ZodDefault<z.ZodNullable<z.ZodString>>
  prefix: z.ZodDefault<z.ZodNullable<z.ZodString>>
  gateway: z.ZodDefault<z.ZodNullable<z.ZodString>>
  ip6prefix: z.ZodDefault<z.ZodNullable<z.ZodString>>
  ip6prefixlen: z.ZodDefault<z.ZodNullable<z.ZodString>>
  ip4prefixlen: z.ZodDefault<z.ZodNullable<z.ZodString>>
  border_relay: z.ZodDefault<z.ZodNullable<z.ZodString>>
  assigned_ipv6: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * Static mode: LAN prefix pool for sub-delegation, e.g. "2001:db8:abcd::/48"
   */
  lan_prefix: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  mode: WanIpv6Mode,
  address: z
    .string()
    .nullable()
    .default(() => null),
  prefix: z
    .string()
    .nullable()
    .default(() => null),
  gateway: z
    .string()
    .nullable()
    .default(() => null),
  ip6prefix: z
    .string()
    .nullable()
    .default(() => null),
  ip6prefixlen: z
    .string()
    .nullable()
    .default(() => null),
  ip4prefixlen: z
    .string()
    .nullable()
    .default(() => null),
  border_relay: z
    .string()
    .nullable()
    .default(() => null),
  assigned_ipv6: z
    .string()
    .nullable()
    .default(() => null),
  /**
   * Static mode: LAN prefix pool for sub-delegation, e.g. "2001:db8:abcd::/48"
   */
  lan_prefix: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description:
        'Static mode: LAN prefix pool for sub-delegation, e.g. "2001:db8:abcd::/48"',
    }),
}).meta({
  id: 'WanIpv6Response',
})
export const WanIpv6SetRequest: z.ZodObject<{
  mode: typeof WanIpv6Mode
  address: z.ZodDefault<z.ZodNullable<z.ZodString>>
  prefix: z.ZodDefault<z.ZodNullable<z.ZodString>>
  gateway: z.ZodDefault<z.ZodNullable<z.ZodString>>
  ip6prefix: z.ZodDefault<z.ZodNullable<z.ZodString>>
  ip6prefixlen: z.ZodDefault<z.ZodNullable<z.ZodString>>
  ip4prefixlen: z.ZodDefault<z.ZodNullable<z.ZodString>>
  border_relay: z.ZodDefault<z.ZodNullable<z.ZodString>>
  /**
   * Static mode: LAN prefix pool for sub-delegation, e.g. "2001:db8:abcd::/48"
   */
  lan_prefix: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  mode: WanIpv6Mode,
  address: z
    .string()
    .nullable()
    .default(() => null),
  prefix: z
    .string()
    .nullable()
    .default(() => null),
  gateway: z
    .string()
    .nullable()
    .default(() => null),
  ip6prefix: z
    .string()
    .nullable()
    .default(() => null),
  ip6prefixlen: z
    .string()
    .nullable()
    .default(() => null),
  ip4prefixlen: z
    .string()
    .nullable()
    .default(() => null),
  border_relay: z
    .string()
    .nullable()
    .default(() => null),
  /**
   * Static mode: LAN prefix pool for sub-delegation, e.g. "2001:db8:abcd::/48"
   */
  lan_prefix: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description:
        'Static mode: LAN prefix pool for sub-delegation, e.g. "2001:db8:abcd::/48"',
    }),
}).meta({
  id: 'WanIpv6SetRequest',
})
export const WanMacResponse: z.ZodObject<{
  strategy: typeof MacStrategy
  mac: z.ZodString
  default_mac: z.ZodString
}> = /* @__PURE__ */ object({
  strategy: MacStrategy,
  mac: z.string(),
  default_mac: z.string(),
}).meta({
  id: 'WanMacResponse',
})
export const WanMacSetRequest: z.ZodObject<{
  strategy: typeof MacStrategy
  mac: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  strategy: MacStrategy,
  mac: z
    .string()
    .nullable()
    .default(() => null),
}).meta({
  id: 'WanMacSetRequest',
})

/**
 * An enabled IPv4 forward overlapping a router- or SNI-owned WAN port.
 */
export const WanPortCollision: z.ZodObject<{
  id: z.ZodString
  label: z.ZodString
  router_service_ports: z.ZodArray<z.ZodString>
  hostname_route_ports: z.ZodArray<typeof SniPortUse>
}> = /* @__PURE__ */ object({
  id: z.string(),
  label: z.string(),
  router_service_ports: z.array(z.string()),
  hostname_route_ports: z.array(SniPortUse),
}).meta({
  id: 'WanPortCollision',
  description:
    'An enabled IPv4 forward overlapping a router- or SNI-owned WAN port.',
})

/**
 * `wifi.set` request: the desired WiFi config. With `preview`, nothing is
 * applied and the result lists the Wi-Fi devices that keep settings for a
 * profile losing its last password.
 */
export const WifiSetRequest: z.ZodIntersection<
  z.ZodObject<{ preview: z.ZodDefault<z.ZodBoolean> }>,
  z.ZodObject<{
    ssid: z.ZodString
    broadcastSeparately: z.ZodBoolean
    /**
     * Unset runs the world regulatory domain.
     */
    country: z.ZodDefault<z.ZodNullable<z.ZodString>>
    radios: z.ZodRecord<z.ZodString, typeof WifiRadio>
    passwords: z.ZodArray<
      z.ZodObject<{
        label: z.ZodString
        profile: z.ZodDefault<z.ZodNullable<typeof ProfileIdOpt>>
        password: z.ZodString
      }>
    >
  }>
> = /* @__PURE__ */ z
  .intersection(
    object({ preview: z.boolean().default(() => false) }),
    object({
      ssid: z.string(),
      broadcastSeparately: z.boolean(),
      /**
       * Unset runs the world regulatory domain.
       */
      country: z
        .string()
        .nullable()
        .default(() => null)
        .meta({
          description: 'Unset runs the world regulatory domain.',
        }),
      radios: z.record(z.string(), WifiRadio),
      passwords: z.array(
        object({
          label: z.string(),
          profile: ProfileIdOpt.nullable().default(() => null),
          password: z.string(),
        }),
      ),
    }),
  )
  .meta({
    id: 'WifiSetRequest',
    description:
      '`wifi.set` request: the desired WiFi config. With `preview`, nothing is\napplied and the result lists the Wi-Fi devices that keep settings for a\nprofile losing its last password.',
  })
export const WifiSetResult: z.ZodObject<{
  /**
   * Filled by a preview only.
   */
  leavingProfile: z.ZodArray<typeof DeviceLeavingProfile>
}> = /* @__PURE__ */ object({
  /**
   * Filled by a preview only.
   */
  leavingProfile: z.array(DeviceLeavingProfile).meta({
    description: 'Filled by a preview only.',
  }),
}).meta({
  id: 'WifiSetResult',
})

/**
 * `wifi.blackout-set` request: the blackout windows plus a confirmation flag.
 * A window covering the router's current time turns Wi-Fi off as soon as it is
 * saved, for every device on it. When the flag is false, `blackout-set` applies
 * nothing and reports that in `BlackoutSetResult` for a confirmation dialog;
 * with the flag true it saves the windows and applies them at once.
 */
export const BlackoutSetRequest: z.ZodIntersection<
  z.ZodObject<{ confirmImmediateBlackout: z.ZodDefault<z.ZodBoolean> }>,
  typeof BlackoutWindows
> = /* @__PURE__ */ z
  .intersection(
    object({ confirmImmediateBlackout: z.boolean().default(() => false) }),
    BlackoutWindows,
  )
  .meta({
    id: 'BlackoutSetRequest',
    description:
      "`wifi.blackout-set` request: the blackout windows plus a confirmation flag.\nA window covering the router's current time turns Wi-Fi off as soon as it is\nsaved, for every device on it. When the flag is false, `blackout-set` applies\nnothing and reports that in `BlackoutSetResult` for a confirmation dialog;\nwith the flag true it saves the windows and applies them at once.",
  })
export const ConfigCheck: z.ZodObject<{
  findings: z.ZodArray<typeof ConfigFinding>
}> = /* @__PURE__ */ object({ findings: z.array(ConfigFinding) }).meta({
  id: 'ConfigCheck',
})

/**
 * A profile's or VPN's own servers. Unset `enabled` keeps the servers unused.
 */
export const DnsList: z.ZodObject<{
  enabled: z.ZodBoolean
  method: typeof DnsMethod
  dnssec: z.ZodCodec<z.ZodOptional<typeof DnsDnssec>, typeof DnsDnssec>
  servers: z.ZodArray<typeof DnsListServer>
}> = /* @__PURE__ */ object({
  enabled: z.boolean(),
  method: DnsMethod,
  dnssec: wire(DnsDnssec.optional(), DnsDnssec),
  servers: z.array(DnsListServer),
}).meta({
  id: 'DnsList',
  description:
    "A profile's or VPN's own servers. Unset `enabled` keeps the servers unused.",
})
export const FlashParams: z.ZodObject<{
  mode: typeof FlashMode
  password: typeof PasswordType
  /**
   * IANA timezone name. An unknown name leaves the default unchanged.
   */
  timezone: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  mode: FlashMode,
  password: PasswordType,
  /**
   * IANA timezone name. An unknown name leaves the default unchanged.
   */
  timezone: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description:
        'IANA timezone name. An unknown name leaves the default unchanged.',
    }),
}).meta({
  id: 'FlashParams',
})

/**
 * Enrolled keys, including ephemeral ones, and the caller's own.
 */
export const KeyList: z.ZodObject<{
  current: z.ZodDefault<z.ZodNullable<z.ZodString>>
  keys: typeof AuthKeys
}> = /* @__PURE__ */ object({
  current: z
    .string()
    .nullable()
    .default(() => null),
  keys: AuthKeys,
}).meta({
  id: 'KeyList',
  description: "Enrolled keys, including ephemeral ones, and the caller's own.",
})
export const NamedProgress: z.ZodObject<{
  name: z.ZodString
  progress: typeof Progress
}> = /* @__PURE__ */ object({ name: z.string(), progress: Progress }).meta({
  id: 'NamedProgress',
})
export const PublishedPortsSetRequest: z.ZodObject<{
  ports: z.ZodArray<typeof PublishedPortInput>
}> = /* @__PURE__ */ object({ ports: z.array(PublishedPortInput) }).meta({
  id: 'PublishedPortsSetRequest',
})

/**
 * [`set`] response. A non-empty collision list means nothing was applied —
 * the caller confirms and re-saves; empty means the request was applied.
 */
export const PublishedPortsSetResult: z.ZodObject<{
  pending_wan_port_collisions: z.ZodArray<typeof WanPortCollision>
}> = /* @__PURE__ */ object({
  pending_wan_port_collisions: z.array(WanPortCollision),
}).meta({
  id: 'PublishedPortsSetResult',
  description:
    '[`set`] response. A non-empty collision list means nothing was applied —\nthe caller confirms and re-saves; empty means the request was applied.',
})
export const SetInitialPasswordParams: z.ZodObject<{
  password: typeof PasswordType
  /**
   * IANA timezone name, e.g. "America/New_York". An unknown name, or any name
   * on a router not yet adopted, is skipped.
   */
  timezone: z.ZodDefault<z.ZodNullable<z.ZodString>>
}> = /* @__PURE__ */ object({
  password: PasswordType,
  /**
   * IANA timezone name, e.g. "America/New_York". An unknown name, or any name
   * on a router not yet adopted, is skipped.
   */
  timezone: z
    .string()
    .nullable()
    .default(() => null)
    .meta({
      description:
        'IANA timezone name, e.g. "America/New_York". An unknown name, or any name\non a router not yet adopted, is skipped.',
    }),
}).meta({
  id: 'SetInitialPasswordParams',
})

/**
 * Response containing all VPN servers
 */
export const VpnServers: z.ZodObject<{
  servers: z.ZodArray<typeof VpnServer>
}> = /* @__PURE__ */ object({ servers: z.array(VpnServer) }).meta({
  id: 'VpnServers',
  description: 'Response containing all VPN servers',
})

/**
 * The WAN DNS list. Servers are kept while the mode is `isp`.
 */
export const WanDnsResponse: z.ZodObject<{
  mode: typeof DnsMode
  method: typeof DnsMethod
  dnssec: typeof DnsDnssec
  servers: z.ZodArray<typeof DnsListServer>
}> = /* @__PURE__ */ object({
  mode: DnsMode,
  method: DnsMethod,
  dnssec: DnsDnssec,
  servers: z.array(DnsListServer),
}).meta({
  id: 'WanDnsResponse',
  description: 'The WAN DNS list. Servers are kept while the mode is `isp`.',
})
export const WanDnsSetRequest: z.ZodObject<{
  mode: typeof DnsMode
  method: typeof DnsMethod
  dnssec: z.ZodCodec<z.ZodOptional<typeof DnsDnssec>, typeof DnsDnssec>
  servers: z.ZodArray<typeof DnsListServer>
}> = /* @__PURE__ */ object({
  mode: DnsMode,
  method: DnsMethod,
  dnssec: wire(DnsDnssec.optional(), DnsDnssec),
  servers: z.array(DnsListServer),
}).meta({
  id: 'WanDnsSetRequest',
})
export const WifiRegulatory: z.ZodObject<{
  /**
   * ISO 3166-1 alpha-2 codes the regulatory database defines.
   */
  countries: z.ZodArray<z.ZodString>
  /**
   * What an access point may use under the current country, by band.
   */
  bands: z.ZodRecord<z.ZodString, typeof BandChannels>
}> = /* @__PURE__ */ object({
  /**
   * ISO 3166-1 alpha-2 codes the regulatory database defines.
   */
  countries: z.array(z.string()).meta({
    description: 'ISO 3166-1 alpha-2 codes the regulatory database defines.',
  }),
  /**
   * What an access point may use under the current country, by band.
   */
  bands: z.record(z.string(), BandChannels).meta({
    description:
      'What an access point may use under the current country, by band.',
  }),
}).meta({
  id: 'WifiRegulatory',
})

/**
 * Snapshot of overall + per-phase progress, sent over WebSocket.
 */
export const FullProgress: z.ZodObject<{
  overall: typeof Progress
  phases: z.ZodArray<typeof NamedProgress>
}> = /* @__PURE__ */ object({
  overall: Progress,
  phases: z.array(NamedProgress),
}).meta({
  id: 'FullProgress',
  description: 'Snapshot of overall + per-phase progress, sent over WebSocket.',
})
export const OutboundVpn: z.ZodObject<{
  id: z.ZodString
  label: z.ZodString
  target: z.ZodString
  enabled: z.ZodBoolean
  used_by: z.ZodArray<z.ZodString>
  /**
   * The tunnel has an IPv4 address.
   */
  supports_ipv4: z.ZodBoolean
  /**
   * True when the VPN's WireGuard interface has at least one IPv6 address;
   * false means profiles routed through this VPN will have IPv6 disabled
   * (per `outbound_supports_ipv6` in profiles.rs).
   */
  supports_ipv6: z.ZodBoolean
  /**
   * The MTU the user set. `None` uses `default_mtu`.
   */
  mtu: z.ZodDefault<z.ZodNullable<z.ZodInt>>
  /**
   * The largest MTU whose packets fit through what this VPN connects via.
   */
  default_mtu: z.ZodInt
  /**
   * Servers reached through the tunnel by the profiles routed through this VPN
   * that have no servers of their own. Off leaves them on the system's DNS.
   */
  dns: typeof DnsList
  status: typeof OutboundVpnStatus
  /**
   * Seconds since the tunnel's latest handshake, measured on the router.
   * `None` when it has never completed one.
   */
  last_handshake_secs: z.ZodDefault<z.ZodNullable<z.ZodInt>>
}> = /* @__PURE__ */ object({
  id: z.string(),
  label: z.string(),
  target: z.string(),
  enabled: z.boolean(),
  used_by: z.array(z.string()),
  /**
   * The tunnel has an IPv4 address.
   */
  supports_ipv4: z.boolean().meta({
    description: 'The tunnel has an IPv4 address.',
  }),
  /**
   * True when the VPN's WireGuard interface has at least one IPv6 address;
   * false means profiles routed through this VPN will have IPv6 disabled
   * (per `outbound_supports_ipv6` in profiles.rs).
   */
  supports_ipv6: z.boolean().meta({
    description:
      "True when the VPN's WireGuard interface has at least one IPv6 address;\nfalse means profiles routed through this VPN will have IPv6 disabled\n(per `outbound_supports_ipv6` in profiles.rs).",
  }),
  /**
   * The MTU the user set. `None` uses `default_mtu`.
   */
  mtu: z
    .int()
    .nullable()
    .default(() => null)
    .meta({
      description: 'The MTU the user set. `None` uses `default_mtu`.',
    }),
  /**
   * The largest MTU whose packets fit through what this VPN connects via.
   */
  default_mtu: z.int().meta({
    description:
      'The largest MTU whose packets fit through what this VPN connects via.',
  }),
  /**
   * Servers reached through the tunnel by the profiles routed through this VPN
   * that have no servers of their own. Off leaves them on the system's DNS.
   */
  dns: DnsList.meta({
    description:
      "Servers reached through the tunnel by the profiles routed through this VPN\nthat have no servers of their own. Off leaves them on the system's DNS.",
  }),
  status: OutboundVpnStatus,
  /**
   * Seconds since the tunnel's latest handshake, measured on the router.
   * `None` when it has never completed one.
   */
  last_handshake_secs: z
    .int()
    .nullable()
    .default(() => null)
    .meta({
      description:
        "Seconds since the tunnel's latest handshake, measured on the router.\n`None` when it has never completed one.",
    }),
}).meta({
  id: 'OutboundVpn',
})
export const OutboundVpnCreateRequest: z.ZodObject<{
  label: z.ZodString
  target: z.ZodString
  /**
   * Raw WireGuard .conf file contents
   */
  config: z.ZodString
  /**
   * The VPN's DNS servers. Absent uses the config's `DNS =` servers, in plain DNS.
   */
  dns: z.ZodDefault<z.ZodNullable<typeof DnsList>>
}> = /* @__PURE__ */ object({
  label: z.string(),
  target: z.string(),
  /**
   * Raw WireGuard .conf file contents
   */
  config: z.string().meta({
    description: 'Raw WireGuard .conf file contents',
  }),
  /**
   * The VPN's DNS servers. Absent uses the config's `DNS =` servers, in plain DNS.
   */
  dns: DnsList.nullable()
    .default(() => null)
    .meta({
      description:
        "The VPN's DNS servers. Absent uses the config's `DNS =` servers, in plain DNS.",
    }),
}).meta({
  id: 'OutboundVpnCreateRequest',
})
export const OutboundVpnUpdateRequest: z.ZodObject<{
  id: z.ZodString
  label: z.ZodString
  target: z.ZodString
  /**
   * The user's MTU. `None` (or absent) uses `OutboundVpn::default_mtu`.
   */
  mtu: z.ZodDefault<z.ZodNullable<z.ZodInt>>
  /**
   * Replaces the VPN's DNS servers. Absent keeps them.
   */
  dns: z.ZodDefault<z.ZodNullable<typeof DnsList>>
}> = /* @__PURE__ */ object({
  id: z.string(),
  label: z.string(),
  target: z.string(),
  /**
   * The user's MTU. `None` (or absent) uses `OutboundVpn::default_mtu`.
   */
  mtu: z
    .int()
    .nullable()
    .default(() => null)
    .meta({
      description:
        "The user's MTU. `None` (or absent) uses `OutboundVpn::default_mtu`.",
    }),
  /**
   * Replaces the VPN's DNS servers. Absent keeps them.
   */
  dns: DnsList.nullable()
    .default(() => null)
    .meta({
      description: "Replaces the VPN's DNS servers. Absent keeps them.",
    }),
}).meta({
  id: 'OutboundVpnUpdateRequest',
})
export const ProfileSetRequest: z.ZodIntersection<
  z.ZodObject<{ force: z.ZodDefault<z.ZodBoolean> }>,
  z.ZodIntersection<
    z.ZodObject<{
      gateway_ip: z.ZodString
      outbound: z.ZodString
      lan_access: z.ZodUnion<
        readonly [
          z.ZodLiteral<'ALL'>,
          z.ZodLiteral<'SAME_PROFILE'>,
          z.ZodObject<{ other_profiles: z.ZodArray<typeof ProfileIdOpt> }>,
        ]
      >
      wan_access: typeof WanAccess
      /**
       * The profile's own DNS servers.
       */
      dns: z.ZodCodec<z.ZodOptional<typeof DnsList>, typeof DnsList>
      dns_source: z.ZodDefault<z.ZodString>
      access_to_new_profiles: z.ZodBoolean
      owns_lan: z.ZodBoolean
    }>,
    typeof ProfileIdOpt
  >
> = /* @__PURE__ */ z
  .intersection(
    object({ force: z.boolean().default(() => false) }),
    z.intersection(
      object({
        gateway_ip: z.string(),
        outbound: z.string(),
        lan_access: z.union([
          z.literal('ALL'),
          z.literal('SAME_PROFILE'),
          object({ other_profiles: z.array(ProfileIdOpt) }),
        ]),
        wan_access: WanAccess,
        /**
         * The profile's own DNS servers.
         */
        dns: wire(DnsList.optional(), DnsList).meta({
          description: "The profile's own DNS servers.",
        }),
        dns_source: z.string().default(() => ''),
        access_to_new_profiles: z.boolean(),
        owns_lan: z.boolean(),
      }),
      ProfileIdOpt,
    ),
  )
  .meta({
    id: 'ProfileSetRequest',
  })
export const Api = {
  _PARAMS: /* @__PURE__ */ empty,
  _CHILDREN: {
    activity: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        clear: {
          _PARAMS: /* @__PURE__ */ empty,
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        delete: {
          _PARAMS: /* @__PURE__ */ ActivityDeleteParams,
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        list: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            ActivityListParams,
          ),
          _RETURN: /* @__PURE__ */ ActivityListResponse,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    adopt: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        apply: {
          _PARAMS: /* @__PURE__ */ AdoptApplyReq.meta({
            description:
              'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
          }),
          _RETURN: /* @__PURE__ */ AdoptApplyRes,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        status: {
          _PARAMS: /* @__PURE__ */ empty,
          _RETURN: /* @__PURE__ */ AdoptStatusRes,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    auth: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        'check-initialized': {
          _PARAMS: /* @__PURE__ */ empty,
          _RETURN: /* @__PURE__ */ CheckInitializedRes,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        key: {
          _PARAMS: /* @__PURE__ */ empty,
          _CHILDREN: {
            add: {
              _PARAMS: /* @__PURE__ */ AddKeyParams,
              _RETURN: /* @__PURE__ */ z.null(),
              _ITEM: /* @__PURE__ */ z.never(),
              _FINAL: /* @__PURE__ */ z.null(),
            },
            list: {
              _PARAMS: /* @__PURE__ */ z.intersection(
                z.intersection(
                  object({ format: IoFormat.nullable().default(() => null) }),
                  empty,
                ),
                ListKeysParams,
              ),
              _RETURN: /* @__PURE__ */ KeyList,
              _ITEM: /* @__PURE__ */ z.never(),
              _FINAL: /* @__PURE__ */ z.null(),
            },
            remove: {
              _PARAMS: /* @__PURE__ */ RemoveKeyParams,
              _RETURN: /* @__PURE__ */ z.null(),
              _ITEM: /* @__PURE__ */ z.never(),
              _FINAL: /* @__PURE__ */ z.null(),
            },
          },
        },
        login: {
          _PARAMS: /* @__PURE__ */ LoginParams,
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        logout: {
          _PARAMS: /* @__PURE__ */ LogoutParams,
          _RETURN: /* @__PURE__ */ HasUnenrolledKeys.nullable(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'set-initial-password': {
          _PARAMS: /* @__PURE__ */ SetInitialPasswordParams,
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'set-password': {
          _PARAMS: /* @__PURE__ */ ResetPasswordParams,
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'verify-password': {
          _PARAMS: /* @__PURE__ */ VerifyPasswordParams,
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    backup: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        create: {
          _PARAMS: /* @__PURE__ */ BackupCreateParams,
          _RETURN: /* @__PURE__ */ BackupCreateRes,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        restore: {
          _PARAMS: /* @__PURE__ */ BackupRestoreParams,
          _RETURN: /* @__PURE__ */ BackupRestoreRes,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    config: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        check: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ ConfigCheck,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    devices: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        'data-usage': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            DataUsageReq.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ z.array(DataUsagePoint),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        forget: {
          _PARAMS: /* @__PURE__ */ DeviceMacReq.meta({
            description:
              'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
          }),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        list: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ z.array(Device),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'set-auto-forward': {
          _PARAMS: /* @__PURE__ */ SetAutoForwardRequest.meta({
            description:
              'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
          }),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'set-dns-injection': {
          _PARAMS: /* @__PURE__ */ SetDnsInjectionReq.meta({
            description:
              'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
          }),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'set-router-advertisements': {
          _PARAMS: /* @__PURE__ */ SetRouterAdvertisementsReq.meta({
            description:
              'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
          }),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        update: {
          _PARAMS: /* @__PURE__ */ DeviceUpdateReq.meta({
            description:
              'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
          }),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    diagnostics: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        create: {
          _PARAMS: /* @__PURE__ */ empty,
          _RETURN: /* @__PURE__ */ DiagnosticsCreateRes,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    dir: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        get: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            DirGetArgs,
          ),
          _RETURN: /* @__PURE__ */ z.array(DirEntry),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    dns: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        'injected-list': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ z.array(InjectedDnsRecord),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    ethernet: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        edit: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        get: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ EthernetInfo,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'remove-usb-port': {
          _PARAMS: /* @__PURE__ */ RemoveUsbPortRequest.meta({
            description:
              'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
          }),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        set: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            EthernetSetRequest.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ EthernetSetResult,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    exec: {
      _PARAMS: /* @__PURE__ */ z.intersection(
        z.intersection(
          object({ format: IoFormat.nullable().default(() => null) }),
          empty,
        ),
        ExecReq,
      ),
      _RETURN: /* @__PURE__ */ ExecRes,
      _ITEM: /* @__PURE__ */ z.never(),
      _FINAL: /* @__PURE__ */ z.null(),
    },
    file: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        get: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            GetFileArgs,
          ),
          _RETURN: /* @__PURE__ */ FileContents,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        set: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            SetFileArgs,
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    lan: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        'ipv4-get': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ LanIpv4Response,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'ipv4-set': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            LanIpv4SetRequest.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'ipv6-get': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ LanIpv6Response,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'ipv6-set': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            LanIpv6SetRequest.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    profiles: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        create: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            z
              .intersection(
                object({
                  gateway_ip: z.string(),
                  outbound: z.string(),
                  lan_access: z.union([
                    z.literal('ALL'),
                    z.literal('SAME_PROFILE'),
                    object({ other_profiles: z.array(ProfileIdOpt) }),
                  ]),
                  wan_access: WanAccess,
                  /**
                   * The profile's own DNS servers.
                   */
                  dns: wire(DnsList.optional(), DnsList).meta({
                    description: "The profile's own DNS servers.",
                  }),
                  dns_source: z.string().default(() => ''),
                  access_to_new_profiles: z.boolean(),
                  owns_lan: z.boolean(),
                }),
                ProfileIdOpt,
              )
              .meta({
                description:
                  'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
              }),
          ),
          _RETURN: /* @__PURE__ */ ProfileId,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        delete: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            ProfileDeleteRequest,
          ),
          _RETURN: /* @__PURE__ */ ProfileDeleteResult,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        edit: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            EditArgs,
          ),
          _RETURN: /* @__PURE__ */ ProfileId,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        get: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            ProfileIdOpt,
          ),
          _RETURN: /* @__PURE__ */ z.intersection(
            object({
              gateway_ip: z.string(),
              outbound: z.string(),
              lan_access: z.union([
                z.literal('ALL'),
                z.literal('SAME_PROFILE'),
                object({ other_profiles: z.array(ProfileId) }),
              ]),
              wan_access: WanAccess,
              /**
               * The profile's own DNS servers.
               */
              dns: wire(DnsList.optional(), DnsList).meta({
                description: "The profile's own DNS servers.",
              }),
              dns_source: z.string().default(() => ''),
              access_to_new_profiles: z.boolean(),
              owns_lan: z.boolean(),
            }),
            ProfileId,
          ),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        list: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ z.array(ProfileId),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'schedule-get': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            ScheduleGetParams.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ z.array(ScheduleWindow),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'schedule-set': {
          _PARAMS: /* @__PURE__ */ ScheduleWindows.meta({
            description:
              'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
          }),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        set: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            ProfileSetRequest.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ ProfileId,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'wan-overlaps': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ z.array(WanOverlap),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    'published-ports': {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        'auto-list': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ z.array(AutomaticPortUse),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        list: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ z.array(PublishedPort),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        reconcile: {
          _PARAMS: /* @__PURE__ */ empty,
          _RETURN: /* @__PURE__ */ z.unknown(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        set: {
          _PARAMS: /* @__PURE__ */ PublishedPortsSetRequest.meta({
            description:
              'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
          }),
          _RETURN: /* @__PURE__ */ PublishedPortsSetResult,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'sync-hairpin': {
          _PARAMS: /* @__PURE__ */ empty,
          _RETURN: /* @__PURE__ */ z.unknown(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'wan-changed': {
          _PARAMS: /* @__PURE__ */ empty,
          _RETURN: /* @__PURE__ */ z.unknown(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    setup: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        flash: {
          _PARAMS: /* @__PURE__ */ FlashParams,
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ SetupEvent,
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'get-pubkey': {
          _PARAMS: /* @__PURE__ */ empty,
          _RETURN: /* @__PURE__ */ z.record(z.string(), z.unknown()),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        status: {
          _PARAMS: /* @__PURE__ */ empty,
          _RETURN: /* @__PURE__ */ SetupStatusRes,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    'ssh-keys': {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        add: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            SshKeyAddParams,
          ),
          _RETURN: /* @__PURE__ */ SshKeyResponse,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        delete: {
          _PARAMS: /* @__PURE__ */ SshKeyDeleteParams,
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        list: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ z.array(SshKeyResponse),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    system: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        'apply-remote-access': {
          _PARAMS: /* @__PURE__ */ empty,
          _RETURN: /* @__PURE__ */ z.unknown(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'factory-reset': {
          _PARAMS: /* @__PURE__ */ empty,
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'get-timezones': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ z.array(z.string()),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        info: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ SystemInfoResponse,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        logs: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ LogsResponse,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'logs-follow': {
          _PARAMS: /* @__PURE__ */ FollowLogsParams,
          _RETURN: /* @__PURE__ */ FollowLogsRes,
          _ITEM: /* @__PURE__ */ LogEntry,
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'newer-versions': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ z.array(VersionInfo),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        restart: {
          _PARAMS: /* @__PURE__ */ empty,
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'set-preferences': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            SetPreferencesReq.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ z.unknown(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'set-timezone': {
          _PARAMS: /* @__PURE__ */ SetTimezoneParams.meta({
            description:
              'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
          }),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        update: {
          _PARAMS: /* @__PURE__ */ UpdateSystemParams,
          _RETURN: /* @__PURE__ */ UpdateSystemRes,
          _ITEM: /* @__PURE__ */ FullProgress,
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    uci: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        edit: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            GetArgs,
          ),
          _RETURN: /* @__PURE__ */ z.record(z.string(), z.string()),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        get: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            GetArgs,
          ),
          _RETURN: /* @__PURE__ */ z.record(z.string(), UciFile),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        set: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            z.record(z.string(), UciFile).meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ z.record(z.string(), z.string()),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    'vpn-client': {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        create: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            OutboundVpnCreateRequest.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ OutboundVpnCreateResponse,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        delete: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            OutboundVpnDeleteRequest,
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        list: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ z.array(OutboundVpn),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'set-enabled': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            OutboundVpnSetEnabledRequest.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        update: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            OutboundVpnUpdateRequest.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    'vpn-server': {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        delete: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            DeleteArgs,
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        list: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ VpnServers,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'peer-add': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            PeerAddArgs.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ PeerAddResponse,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'peer-config': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            PeerConfigArgs,
          ),
          _RETURN: /* @__PURE__ */ PeerConfigResponse,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'peer-delete': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            PeerDeleteArgs,
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'peer-reissue': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            PeerReissueArgs,
          ),
          _RETURN: /* @__PURE__ */ PeerAddResponse,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'peer-rename': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            PeerRenameArgs,
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'peer-set-dns-injection': {
          _PARAMS: /* @__PURE__ */ PeerSetDnsInjectionArgs,
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        set: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            SetArgs.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    wan: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        'ddns-get': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ WanDdnsResponse,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'ddns-set': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            WanDdnsSetRequest.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'dns-get': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ WanDnsResponse,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'dns-set': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            WanDnsSetRequest.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'dnscrypt-presets': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ DnscryptPresets,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'ipv4-get': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ WanIpv4Response,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'ipv4-set': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            WanIpv4SetRequest.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'ipv6-get': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ WanIpv6Response,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'ipv6-set': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            WanIpv6SetRequest.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'mac-get': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ WanMacResponse,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'mac-set': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            WanMacSetRequest.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
    wifi: {
      _PARAMS: /* @__PURE__ */ empty,
      _CHILDREN: {
        'blackout-apply': {
          _PARAMS: /* @__PURE__ */ z.unknown(),
          _RETURN: /* @__PURE__ */ z.unknown(),
          _OPAQUE: true as const,
        },
        'blackout-get': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ z.array(BlackoutWindow),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'blackout-set': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            BlackoutSetRequest.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ BlackoutSetResult,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        edit: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ z.null(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        'generate-password': {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ z.string(),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        get: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ object({
            ssid: z.string(),
            broadcastSeparately: z.boolean(),
            /**
             * Unset runs the world regulatory domain.
             */
            country: z
              .string()
              .nullable()
              .default(() => null)
              .meta({
                description: 'Unset runs the world regulatory domain.',
              }),
            radios: z.record(z.string(), WifiRadio),
            passwords: z.array(
              object({
                label: z.string(),
                profile: ProfileId.nullable().default(() => null),
                password: z.string(),
              }),
            ),
          }),
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        regulatory: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            empty,
          ),
          _RETURN: /* @__PURE__ */ WifiRegulatory,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
        set: {
          _PARAMS: /* @__PURE__ */ z.intersection(
            z.intersection(
              object({ format: IoFormat.nullable().default(() => null) }),
              empty,
            ),
            WifiSetRequest.meta({
              description:
                'A clap-compatible wrapper that reads the inner value as JSON from stdin\ninstead of from CLI args. Used for commands that take complex structured\ninput (entire profile objects, etc.).\n\nThis is a thin wrapper around `startos::util::serde::StdinDeserializable`\nthat adds a `CommandFactory` impl so it can be used directly as a handler\n`Params` type (rather than flattened inside a `#[derive(Parser)]` struct,\nwhich is how startos uses its version).',
            }),
          ),
          _RETURN: /* @__PURE__ */ WifiSetResult,
          _ITEM: /* @__PURE__ */ z.never(),
          _FINAL: /* @__PURE__ */ z.null(),
        },
      },
    },
  },
}
/**
 * MCP tool descriptions of a schema tree's callable methods, the catalog
 * `rpc_toolkit::mcp::McpServer` serves. Methods without bindings are omitted;
 * an `outputSchema` describes object results only, as MCP requires.
 */
export function toolCatalog(tree: unknown): object[] {
  type JsonSchema = {
    type?: unknown
    allOf?: unknown
    $ref?: unknown
    $defs?: { [name: string]: JsonSchema }
    [keyword: string]: unknown
  }
  type Node = {
    _PARAMS: z.ZodType
    _RETURN?: z.ZodType
    _CHILDREN?: { [name: string]: Node }
    _OPAQUE?: true
  }
  const render = (schema: z.ZodType, io: 'input' | 'output'): JsonSchema => {
    const rendered = z.toJSONSchema(schema, {
      io,
      unrepresentable: 'any',
    }) as JsonSchema
    const ref = rendered.$ref
    const root =
      typeof ref === 'string' && ref.startsWith('#/$defs/')
        ? rendered.$defs?.[ref.slice('#/$defs/'.length)]
        : undefined
    if (!root) return rendered
    const { $ref, ...rest } = rendered
    return { ...rest, ...root }
  }
  const isObject = (schema: JsonSchema) =>
    schema.type === 'object' ||
    (schema.type === undefined && Array.isArray(schema.allOf))
  const tools: object[] = []
  const walk = (node: Node, path: string[]) => {
    if (path.length && node._RETURN && !node._OPAQUE) {
      const input = render(node._PARAMS, 'input')
      if (input.type === undefined || input.type === 'object') {
        const output = render(node._RETURN, 'output')
        tools.push({
          name: path.join('.'),
          inputSchema: { ...input, type: 'object' },
          ...(isObject(output)
            ? { outputSchema: { ...output, type: 'object' } }
            : {}),
        })
      }
    }
    for (const [name, child] of Object.entries(node._CHILDREN ?? {})) {
      walk(child, [...path, name])
    }
  }
  walk(tree as Node, [])
  return tools
}
