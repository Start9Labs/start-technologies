import type { RPCErrorDetails, RPCResponse } from '../types/rpc.types'
import { getRpcErrorDetails, getRpcErrorMessage } from '../util/rpc.util'

export class RpcError {
  constructor(
    private readonly error: RPCErrorDetails,
    readonly meta?: RPCResponse<unknown>['meta'],
  ) {}

  readonly code = this.error.code
  readonly message = `RPC ERROR: ${getRpcErrorMessage(this.error)}`
  /** The server's explanation, without the error kind. */
  readonly details = getRpcErrorDetails(this.error.data)
}
