import * as T from '../types'
import { once } from '../util'
import { AddressReceipt } from './AddressReceipt'

declare const UpdateServiceInterfacesProof: unique symbol
export type UpdateServiceInterfacesReceipt = {
  [UpdateServiceInterfacesProof]: never
}

export type ServiceInterfacesReceipt = Array<T.AddressInfo[] & AddressReceipt>
export type SetServiceInterfaces<Output extends ServiceInterfacesReceipt> =
  (opts: { effects: T.Effects }) => Promise<Output>
export type UpdateServiceInterfaces = (effects: T.Effects) => Promise<null>
export type SetupServiceInterfaces = <Output extends ServiceInterfacesReceipt>(
  fn: SetServiceInterfaces<Output>,
) => UpdateServiceInterfaces
export const NO_INTERFACE_CHANGES = {} as UpdateServiceInterfacesReceipt
export const setupServiceInterfaces: SetupServiceInterfaces = <
  Output extends ServiceInterfacesReceipt,
>(
  fn: SetServiceInterfaces<Output>,
) => {
  return (async (effects: T.Effects) => {
    const bindings: T.BindIdInput[] = []
    const interfaces: T.ServiceInterfaceId[] = []
    await fn({
      effects: {
        ...effects,
        bind: (params: T.BindParamsInput) => {
          bindings.push({
            id: params.id,
            bindId: params.bindId ?? params.internalPort,
          })
          return effects.bind(params)
        },
        bindRange: (params: T.BindRangeParamsInput) => {
          // clearBindings matches a range by its internal start port.
          bindings.push({
            id: params.id,
            bindId: params.internalStartPort,
          })
          return effects.bindRange(params)
        },
        exportServiceInterface: (
          params: T.ExportServiceInterfaceParamsInput,
        ) => {
          interfaces.push(params.id)
          return effects.exportServiceInterface(params)
        },
        exportRangeServiceInterface: (
          params: T.ExportRangeServiceInterfaceParamsInput,
        ) => {
          interfaces.push(params.id)
          return effects.exportRangeServiceInterface(params)
        },
        retireHost: () => {
          throw new Error(
            'MultiHost.retire() cannot be called from setupInterfaces: this pass ends by disabling everything it did not declare, so the outcome would depend on statement order. Retire from a migration up().',
          )
        },
        retireBinding: () => {
          throw new Error(
            'MultiHost.retireBinding() cannot be called from setupInterfaces: this pass ends by disabling everything it did not declare, so the outcome would depend on statement order. Retire from a migration up().',
          )
        },
      },
    })
    await effects.clearBindings({ except: bindings })
    await effects.clearServiceInterfaces({ except: interfaces })
    return null
  }) as UpdateServiceInterfaces
}
