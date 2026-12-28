import * as z from '../z'
import { Effects } from '../Effects'
import { Origin } from './Origin'
import { RangeOrigin } from './RangeOrigin'
import {
  AddSslOptionsInput as AddSslOptions,
  ProxyOptions,
} from '../osBindings'
import { Security } from '../osBindings'
import { BindOptionsInput } from '../osBindings'
import { AlpnInfo } from '../osBindings'
import { ProxyAuth } from '../osBindings'
import { BasicCredential } from '../osBindings'
import { UpstreamCertValidation } from '../osBindings'

export {
  AddSslOptions,
  Security,
  ProxyOptions,
  ProxyAuth,
  BasicCredential,
  UpstreamCertValidation,
}

export type BindOptions = Omit<BindOptionsInput, 'addSsl' | 'proxy'> & {
  addSsl?: AddSslOptions | null
  proxy?: Partial<ProxyOptions> | null
}

const defaultHttpProxy = {
  type: 'http',
  addXForwardedHeaders: true,
  auth: null,
} as const satisfies ProxyOptions

export const knownProtocols = {
  http: {
    secure: null,
    defaultPort: 80,
    transport: ['tcp'],
    withSsl: 'https',
    alpn: ['http/1.1'] as AlpnInfo,
    proxy: defaultHttpProxy,
  },
  https: {
    secure: { ssl: true },
    defaultPort: 443,
    transport: ['tcp'],
    proxy: defaultHttpProxy,
  },
  ws: {
    secure: null,
    defaultPort: 80,
    transport: ['tcp'],
    withSsl: 'wss',
    alpn: ['http/1.1'] as AlpnInfo,
    proxy: defaultHttpProxy,
  },
  wss: {
    secure: { ssl: true },
    defaultPort: 443,
    transport: ['tcp'],
    proxy: defaultHttpProxy,
  },
  ssh: {
    secure: { ssl: false },
    defaultPort: 22,
    transport: ['tcp'],
    proxy: null,
  },
  dns: {
    secure: { ssl: false },
    defaultPort: 53,
    transport: ['tcp', 'udp'],
    proxy: null,
  },
} as const

export type Scheme = string | null

type BindOptionsByKnownProtocol = {
  protocol: keyof typeof knownProtocols
  preferredExternalPort?: BindOptions['preferredExternalPort']
  /** Non-empty protocol set; a string selects one protocol. Defaults to `knownProtocols`. */
  transport?: BindOptions['transport']
  addSsl?: Partial<AddSslOptions> | null
  proxy?: BindOptions['proxy']
}

export type BindOptionsByProtocol =
  | BindOptionsByKnownProtocol
  | (BindOptions & { protocol: null })

function resolveProxyOptions(
  defaults: ProxyOptions | null,
  override: BindOptions['proxy'],
): ProxyOptions | null {
  const proxy = override === undefined ? defaults : override
  return proxy === null ? null : { ...defaultHttpProxy, ...defaults, ...proxy }
}

const hasStringProtocol = (v: unknown): v is { protocol: string } =>
  z.looseObject({ protocol: z.string() }).validate(v)

/**
 * Hard cap on how many ports a single {@link MultiHost.bindPortRange} call
 * can claim. Mirrors `MAX_BIND_PORT_RANGE_SIZE` in StartOS's bind effect.
 */
export const MAX_BIND_PORT_RANGE_SIZE = 500

export type BindPortRangeOptions = {
  /** Non-empty protocol set; a string selects one protocol. Defaults to TCP and UDP. */
  transport?: BindOptions['transport']
  /** First internal (container-side) port in the range. */
  internalStartPort: number
  /**
   * First external (host-side / WAN) port in the range. May differ from
   * `internalStartPort`: the forward maps the external range onto the
   * internal range by offset (`externalStartPort + i` → `internalStartPort
   * + i`) via an nft verdict map. Use the same value for the common
   * port-preserving case.
   */
  externalStartPort: number
  /**
   * Number of contiguous ports in the range. Must be in `[2, 500]`. For a
   * single port use {@link MultiHost.bindPort}.
   */
  numberOfPorts: number
}

type InternalPort<Id extends string | number> = [Id] extends [number]
  ? {
      /** The port the service listens on inside the container. Defaults to `bindId`. */
      internalPort?: number
    }
  : {
      /** The port the service listens on inside the container. */
      internalPort: number
    }

export class MultiHost {
  constructor(
    readonly options: {
      effects: Effects
      id: string
    },
  ) {}

  /**
   * @description Use this function to bind the host to an internal port and configured options for protocol, security, and external port.
   *
   * @param bindId - The binding's ID within this host: the internal port, or a name of your choosing.
   * External ports, the user's address choices and exported interfaces belong to the ID, so a binding
   * keeps them when its internal port changes.
   * @param options - The protocol options for this binding. `internalPort` is required when `bindId` is a name.
   * @returns A multi-origin that is capable of exporting one or more service interfaces.
   * @example
   * In this example, we bind a previously created multi-host to port 80, then select the http protocol and request an external port of 8332.
   *
   * ```
    const uiMultiOrigin = await uiMulti.bindPort(80, {
      protocol: 'http',
      preferredExternalPort: 8332,
    })
   * ```
   */
  async bindPort<Id extends string | number>(
    bindId: Id,
    options: BindOptionsByProtocol & InternalPort<Id>,
  ): Promise<Origin> {
    const port = options.internalPort ?? bindId
    if (typeof port !== 'number') {
      throw new Error(`binding '${bindId}' requires an internalPort`)
    }
    if (hasStringProtocol(options)) {
      return await this.bindPortForKnown(options, bindId, port)
    } else {
      return await this.bindPortForUnknown(bindId, port, options)
    }
  }

  /**
   * Bind a contiguous port range using a non-empty protocol set, defaulting to TCP and UDP.
   *
   * Intended for real-time / WebRTC servers (coturn, RTP, SIP) and other
   * pooled-port protocols (bitcoin ZMQ, FTP data) that need a public port
   * range. The whole range is allocated atomically; any partial collision
   * with already-bound external ports is a hard error.
   *
   * `externalStartPort` may differ from `internalStartPort` — the forward
   * maps the external range onto the internal range by offset.
   *
   * Constraints:
   * - `numberOfPorts` must be in `[2, {@link MAX_BIND_PORT_RANGE_SIZE}]`. For
   *   a single port use {@link MultiHost.bindPort}.
   * - All `numberOfPorts` external ports starting at `externalStartPort`
   *   must be free and non-restricted.
   *
   * Returns a {@link RangeOrigin}, on which you call `.export(builder)` with a
   * `sdk.createRangeInterface(...)` builder to register the range's single,
   * restricted `api` service interface (no SSL, no path/query/auth).
   *
   * @example
   * ```
   * const turn = await sdk.MultiHost.of(effects, 'turn-relay').bindPortRange({
   *   internalStartPort: 49152,
   *   externalStartPort: 49152,
   *   numberOfPorts: 100,
   * })
   * await turn.export(
   *   sdk.createRangeInterface(effects, {
   *     id: 'turn-relay',
   *     name: 'TURN Relay',
   *     description: 'WebRTC media relay ports',
   *   }),
   * )
   * ```
   */
  async bindPortRange(options: BindPortRangeOptions): Promise<RangeOrigin> {
    const { internalStartPort, externalStartPort, numberOfPorts, transport } =
      options
    if (!Number.isInteger(numberOfPorts) || numberOfPorts < 2) {
      throw new Error(
        `numberOfPorts must be an integer >= 2; use bindPort for a single port`,
      )
    }
    if (numberOfPorts > MAX_BIND_PORT_RANGE_SIZE) {
      throw new Error(
        `numberOfPorts (${numberOfPorts}) exceeds maximum (${MAX_BIND_PORT_RANGE_SIZE})`,
      )
    }
    // StartOS rejects additional reserved ports during allocation.
    for (const [name, start] of [
      ['internalStartPort', internalStartPort],
      ['externalStartPort', externalStartPort],
    ] as const) {
      if (!Number.isInteger(start) || start <= 1024) {
        throw new Error(
          `${name} (${start}) must be an integer greater than 1024; ports <= 1024 are reserved`,
        )
      }
      if (start + numberOfPorts - 1 > 65535) {
        throw new Error(
          `${name} range [${start}, ${start + numberOfPorts - 1}] is out of bounds`,
        )
      }
    }
    await this.options.effects.bindRange({
      id: this.options.id,
      internalStartPort,
      externalStartPort,
      numberOfPorts,
      transport,
    })

    return new RangeOrigin(
      this,
      internalStartPort,
      externalStartPort,
      numberOfPorts,
    )
  }

  /**
   * Permanently remove this host and everything under it.
   *
   * This undoes the host itself, not a `setupInterfaces` pass. That pass ends
   * by *disabling* every binding it did not just declare, which keeps the row,
   * its external port claim and the user's per-address choices, so an address
   * survives a pass that omitted it. Retiring deletes:
   *
   * - every binding and port range on this host, and their service interfaces
   * - the user's public and private domains for this host
   * - the user's per-address enable/disable and WAN opt-in choices
   * - the external port reservations, which return to the server's pool
   *
   * Irreversible, and it destroys configuration the user created, so name the
   * host in your release notes when a release retires one. Binding this id
   * again creates a new, empty host with none of that setup.
   *
   * Call it from a migration's `up()`, in the version that stops binding the
   * host. Retiring an id you still bind just recreates it, minus the user's
   * setup.
   *
   * @returns `true` if a host was removed, `false` if there was none — the
   * normal result on a re-run, not an error.
   *
   * @example
   * ```
   * // 2.0 renamed this host to `ui`; drop the 1.x one.
   * await sdk.MultiHost.of(effects, 'ui-multi').retire()
   * ```
   */
  async retire(): Promise<boolean> {
    return this.options.effects.retireHost({ id: this.options.id })
  }

  /**
   * Permanently remove a single binding from this host — the inverse of
   * {@link MultiHost.bindPort} — for a service that dropped one port but kept
   * the rest. Removes whichever of the single port and the port range answers
   * to `bindId`, and both if both do.
   *
   * Takes the binding's service interfaces with it and returns its external
   * ports to the server's pool. Binding the port again creates a fresh binding
   * on the surviving host. The host keeps its domains: retiring the last
   * binding does not retire the host, so a domain can be left addressing
   * nothing — retire the host itself if it is going away.
   *
   * @param bindId - the ID passed to {@link MultiHost.bindPort}, or the
   * `internalStartPort` passed to
   * {@link MultiHost.bindPortRange}
   * @returns `true` if something was removed, `false` if nothing was bound
   * there — the normal result on a re-run, not an error.
   *
   * @example
   * ```
   * // upstream dropped the bundled metrics listener in 3.0
   * await sdk.MultiHost.of(effects, 'api').retireBinding(9090)
   * ```
   */
  async retireBinding(bindId: string | number): Promise<boolean> {
    return this.options.effects.retireBinding({ id: this.options.id, bindId })
  }

  /** @deprecated Use {@link MultiHost.retireBinding}. */
  async retirePort(internalPort: number): Promise<boolean> {
    return this.retireBinding(internalPort)
  }

  private async bindPortForUnknown(
    bindId: string | number,
    internalPort: number,
    options: Extract<BindOptionsByProtocol, { protocol: null }>,
  ) {
    const { protocol, ...bindOptions } = options
    const binderOptions = {
      id: this.options.id,
      ...bindOptions,
      bindId,
      internalPort,
      proxy: resolveProxyOptions(null, options.proxy),
    }
    await this.options.effects.bind(binderOptions)

    return new Origin(this, bindId, null, null)
  }

  private async bindPortForKnown(
    options: BindOptionsByKnownProtocol,
    bindId: string | number,
    internalPort: number,
  ) {
    const protoInfo = knownProtocols[options.protocol]
    const preferredExternalPort =
      options.preferredExternalPort ||
      knownProtocols[options.protocol].defaultPort
    const sslProto = this.getSslProto(options)
    const addSsl =
      options.addSsl !== null && (sslProto || options.addSsl)
        ? {
            preferredExternalPort: sslProto
              ? knownProtocols[sslProto].defaultPort
              : 443,
            alpn: 'alpn' in protoInfo ? protoInfo.alpn : null,
            ...options.addSsl,
          }
        : null
    const proxy = resolveProxyOptions(protoInfo.proxy, options.proxy)

    const secure: Security | null = protoInfo.secure ?? null

    await this.options.effects.bind({
      id: this.options.id,
      bindId,
      internalPort,
      preferredExternalPort,
      transport: options.transport ?? [...protoInfo.transport],
      addSsl,
      secure,
      proxy,
    })

    return new Origin(this, bindId, options.protocol, sslProto)
  }

  private getSslProto(options: BindOptionsByKnownProtocol) {
    const proto = options.protocol
    const protoInfo = knownProtocols[proto]
    if ('withSsl' in protoInfo && protoInfo.withSsl) {
      return options.addSsl === null ? null : protoInfo.withSsl
    }
    if (protoInfo.secure?.ssl) return proto
    return null
  }
}
