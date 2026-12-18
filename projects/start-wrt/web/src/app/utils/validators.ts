import { AbstractControl, ValidationErrors, ValidatorFn } from '@angular/forms'

export class CustomValidators {
  static ipv4(): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value) return null

      const ipv4Regex = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/
      const match = control.value.match(ipv4Regex)

      if (!match) return { ipv4: true }

      // Validate each octet is 0-255
      const octets = [match[1], match[2], match[3], match[4]]
      const valid = octets.every(octet => {
        const num = parseInt(octet, 10)
        return num >= 0 && num <= 255
      })

      return valid ? null : { ipv4: true }
    }
  }

  static ipv6(): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value) return null

      // Simplified IPv6 validation (full validation is complex)
      const ipv6Regex =
        /^(([0-9a-fA-F]{1,4}:){7}[0-9a-fA-F]{1,4}|([0-9a-fA-F]{1,4}:){1,7}:|([0-9a-fA-F]{1,4}:){1,6}:[0-9a-fA-F]{1,4}|([0-9a-fA-F]{1,4}:){1,5}(:[0-9a-fA-F]{1,4}){1,2}|([0-9a-fA-F]{1,4}:){1,4}(:[0-9a-fA-F]{1,4}){1,3}|([0-9a-fA-F]{1,4}:){1,3}(:[0-9a-fA-F]{1,4}){1,4}|([0-9a-fA-F]{1,4}:){1,2}(:[0-9a-fA-F]{1,4}){1,5}|[0-9a-fA-F]{1,4}:((:[0-9a-fA-F]{1,4}){1,6})|:((:[0-9a-fA-F]{1,4}){1,7}|:))$/

      return ipv6Regex.test(control.value) ? null : { ipv6: true }
    }
  }

  /** Takes the router's address with its prefix length, as in `192.168.2.1/24`. */
  static ipv4HostIn(network: string): ValidatorFn {
    const [router = '', bits = ''] = network.split('/')
    const size = 2 ** (32 - Number(bits))
    const toInt = (ip: string) =>
      ip.split('.').reduce((acc, octet) => acc * 256 + Number(octet), 0)
    const subnet = Math.floor(toInt(router) / size)
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value || CustomValidators.ipv4()(control)) return null
      const ip = toInt(control.value)
      if (Math.floor(ip / size) !== subnet) return { outsideProfile: true }
      const host = ip % size
      return host === 0 || host === size - 1 || control.value === router
        ? { notHost: true }
        : null
    }
  }

  static ipv4OrIpv6(): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value) return null

      const ipv4Result = CustomValidators.ipv4()(control)
      const ipv6Result = CustomValidators.ipv6()(control)

      // Valid if either IPv4 or IPv6 is valid
      return ipv4Result === null || ipv6Result === null ? null : { ip: true }
    }
  }

  static prefix(min: number, max: number): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value) return null

      const value = control.value.replace(/^\//, '')
      const num = parseInt(value, 10)

      if (isNaN(num) || num < min || num > max) {
        return { prefix: { min, max } }
      }

      return null
    }
  }

  static mac(): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value) return null

      // MAC address format: XX:XX:XX:XX:XX:XX or XX-XX-XX-XX-XX-XX
      const macRegex = /^([0-9A-Fa-f]{2}[:-]){5}([0-9A-Fa-f]{2})$/

      return macRegex.test(control.value) ? null : { mac: true }
    }
  }

  static hostname(): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value) return null

      // RFC 1123: letters, digits, hyphens; no leading/trailing hyphen; max 63 chars
      const hostnameRegex = /^[a-zA-Z0-9]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?$/

      return hostnameRegex.test(control.value) ? null : { hostname: true }
    }
  }

  static duplicateSubnet(used: number[]): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null => {
      if (control.value == null) return null
      return used.includes(control.value) ? { duplicateSubnet: true } : null
    }
  }

  static upstreamSubnet(upstream: number[]): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null =>
      upstream.includes(control.value) ? { upstreamSubnet: true } : null
  }

  static outsideTunnel(tunnelNetworks: () => readonly string[]): ValidatorFn {
    return ({ value }: AbstractControl): ValidationErrors | null =>
      isPrivateIpv4Network(value ?? '') &&
      tunnelNetworks().some(network => ipv4NetworksOverlap(value, network))
        ? { tunnelNetwork: true }
        : null
  }

  static upstreamNetwork(allowIpv6: () => boolean): ValidatorFn {
    return ({ value }: AbstractControl): ValidationErrors | null => {
      if (!value?.trim() || isPrivateIpv4Network(value)) return null
      if (allowIpv6()) {
        return isUniqueLocalNetwork(value) ? null : { upstreamNetwork6: true }
      }
      return { upstreamNetwork: true }
    }
  }

  static duplicateName(existing: string[]): ValidatorFn {
    const names = new Set(existing.map(n => n.trim().toLowerCase()))
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value) return null
      return names.has(control.value.trim().toLowerCase())
        ? { duplicateName: true }
        : null
    }
  }

  /**
   * Linux interface names are limited to 15 chars (IFNAMSIZ = 16 including NUL).
   * The backend prefixes with "wg_" (3 chars), leaving 12 for the sanitized label.
   * Sanitization: lowercase, non-alphanumeric → underscore.
   */
  static interfaceNameLength(prefix: string, maxTotal: number): ValidatorFn {
    const maxSanitized = maxTotal - prefix.length
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value) return null
      const sanitized = control.value.toLowerCase().replace(/[^a-z0-9]/g, '_')
      return sanitized.length > maxSanitized
        ? {
            interfaceNameLength: {
              max: maxTotal,
              prefix,
              current: prefix.length + sanitized.length,
            },
          }
        : null
    }
  }

  static ipv4List(): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value) return null

      const items = control.value
        .split(',')
        .map((s: string) => s.trim())
        .filter(Boolean)

      for (const item of items) {
        // Check if it's a CIDR (IP/prefix)
        if (item.includes('/')) {
          const [ip, prefix] = item.split('/')
          if (!isValidIpv4(ip)) return { ipv4List: true }
          const prefixNum = parseInt(prefix, 10)
          if (isNaN(prefixNum) || prefixNum < 0 || prefixNum > 32)
            return { ipv4List: true }
        } else {
          // Plain IP
          if (!isValidIpv4(item)) return { ipv4List: true }
        }
      }
      return null
    }
  }
}

/** Third octets of the `/24`s in a `/16` block that overlap a `/24` or narrower network. */
export function overlappingSubnets(
  networks: readonly string[],
  [first, second]: readonly [number, number],
): number[] {
  const parsed = networks.flatMap(network => {
    const [address = '', length = '32'] = network.split('/')
    if (!isValidIpv4(address) || !(Number(length) >= 24)) return []
    const mask = 0xffffff00
    return [{ base: (toInt(address) & mask) >>> 0, mask }]
  })
  return Array.from({ length: 255 }, (_, third) => third).filter(third =>
    parsed.some(
      ({ base, mask }) =>
        (toInt(`${first}.${second}.${third}.0`) & mask) >>> 0 === base,
    ),
  )
}

/** An RFC 1918 network or address, such as `192.168.8.0/24`. */
export function isPrivateIpv4Network(network: string): boolean {
  const [address = '', length = '32', ...rest] = network.trim().split('/')
  const prefix = Number(length)
  if (rest.length || !isValidIpv4(address) || !/^\d+$/.test(length))
    return false
  if (prefix > 32) return false
  const [a, b] = address.split('.').map(Number)
  return (
    (a === 10 && prefix >= 8) ||
    (a === 172 && b! >= 16 && b! <= 31 && prefix >= 12) ||
    (a === 192 && b === 168 && prefix >= 16)
  )
}

function ipv4NetworksOverlap(a: string, b: string): boolean {
  const [first = '', firstLength = '32'] = a.trim().split('/')
  const [second = '', secondLength = '32'] = b.trim().split('/')
  if (!isValidIpv4(first) || !isValidIpv4(second)) return false
  const size = 2 ** (32 - Math.min(Number(firstLength), Number(secondLength)))
  return Math.floor(toInt(first) / size) === Math.floor(toInt(second) / size)
}

function isUniqueLocalNetwork(network: string): boolean {
  const [address = '', length = '128', ...rest] = network.trim().split('/')
  return (
    !rest.length &&
    /^\d+$/.test(length) &&
    Number(length) >= 7 &&
    Number(length) <= 128 &&
    /^f[cd][0-9a-f]{0,2}:[0-9a-f:]*$/i.test(address) &&
    address.split('::').length <= 2
  )
}

function toInt(ip: string): number {
  return ip.split('.').reduce((n, octet) => (n << 8) + Number(octet), 0) >>> 0
}

export function isValidIpv4(ip: string): boolean {
  const ipv4Regex = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/
  const match = ip.match(ipv4Regex)
  if (!match) return false
  return [match[1], match[2], match[3], match[4]].every(octet => {
    const num = parseInt(octet, 10)
    return num >= 0 && num <= 255
  })
}
