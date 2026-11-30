import { z } from 'zod'
const object = <Shape extends z.core.$ZodLooseShape>(shape: Shape) =>
  z.object(shape).meta({ additionalProperties: true })
const empty: z.ZodType<{}, {}> = /* @__PURE__ */ object({})
const literal_0 = /* @__PURE__ */ z.union([z.bigint(), z.number().int().safe()])
const literal_1 = /* @__PURE__ */ z.instanceof(Uint8Array)
const literal_2 = /* @__PURE__ */ z.string()
export const BinaryRequestCommitment: z.ZodObject<{
  timestamp: typeof literal_0
  nonce: typeof literal_0
  size: typeof literal_0
  blake3: typeof literal_1
}> = /* @__PURE__ */ object({
  timestamp: literal_0.meta({
    description: 'A CBOR integer whose JavaScript decoder may return a bigint.',
  }),
  nonce: literal_0.meta({
    description: 'A CBOR integer whose JavaScript decoder may return a bigint.',
  }),
  size: literal_0.meta({
    description: 'A CBOR integer whose JavaScript decoder may return a bigint.',
  }),
  blake3: literal_1.meta({
    description:
      'A binary byte string, without a text encoding or an integer-array fallback.',
  }),
}).meta({
  id: 'BinaryRequestCommitment',
})
export const Guid: typeof literal_2 = /* @__PURE__ */ literal_2.meta({
  id: 'Guid',
})

/**
 * Why a server refused a client hello.
 */
export const Rejection: z.ZodUnion<
  readonly [
    z.ZodIntersection<
      z.ZodObject<{
        /**
         * Framing, CBOR, field, role or key material the protocol does not accept.
         */
        code: z.ZodLiteral<'malformed'>
      }>,
      typeof empty
    >,
    z.ZodIntersection<
      z.ZodObject<{
        /**
         * A protocol name or version this server does not speak.
         */
        code: z.ZodLiteral<'unsupportedProtocol'>
      }>,
      typeof empty
    >,
    z.ZodIntersection<
      z.ZodObject<{
        /**
         * A proof that verifies the captured body under none of this server's names.
         */
        code: z.ZodLiteral<'invalidSignature'>
      }>,
      typeof empty
    >,
    z.ZodIntersection<
      z.ZodObject<{
        /**
         * A hello for a different endpoint than the one it reached.
         */
        code: z.ZodLiteral<'wrongTarget'>
      }>,
      typeof empty
    >,
    z.ZodIntersection<
      z.ZodObject<{
        /**
         * A continuation hello from another identity than the one that opened it.
         */
        code: z.ZodLiteral<'wrongPeer'>
      }>,
      typeof empty
    >,
    z.ZodIntersection<
      z.ZodObject<{
        /**
         * A nonce this server has already accepted.
         */
        code: z.ZodLiteral<'reusedNonce'>
      }>,
      typeof empty
    >,
    z.ZodIntersection<
      z.ZodObject<{
        /**
         * A timestamp outside the window of this server's synchronized clock.
         * The rejected nonce stays unrecorded.
         */
        code: z.ZodLiteral<'clockSkew'>
      }>,
      z.ZodObject<{
        /**
         * The server's clock in Unix seconds.
         */
        timestamp: typeof literal_0
      }>
    >,
  ]
> = /* @__PURE__ */ z
  .union([
    z.intersection(
      object({
        /**
         * Framing, CBOR, field, role or key material the protocol does not accept.
         */
        code: z.literal('malformed').meta({
          description:
            'Framing, CBOR, field, role or key material the protocol does not accept.',
        }),
      }),
      empty,
    ),
    z.intersection(
      object({
        /**
         * A protocol name or version this server does not speak.
         */
        code: z.literal('unsupportedProtocol').meta({
          description: 'A protocol name or version this server does not speak.',
        }),
      }),
      empty,
    ),
    z.intersection(
      object({
        /**
         * A proof that verifies the captured body under none of this server's names.
         */
        code: z.literal('invalidSignature').meta({
          description:
            "A proof that verifies the captured body under none of this server's names.",
        }),
      }),
      empty,
    ),
    z.intersection(
      object({
        /**
         * A hello for a different endpoint than the one it reached.
         */
        code: z.literal('wrongTarget').meta({
          description:
            'A hello for a different endpoint than the one it reached.',
        }),
      }),
      empty,
    ),
    z.intersection(
      object({
        /**
         * A continuation hello from another identity than the one that opened it.
         */
        code: z.literal('wrongPeer').meta({
          description:
            'A continuation hello from another identity than the one that opened it.',
        }),
      }),
      empty,
    ),
    z.intersection(
      object({
        /**
         * A nonce this server has already accepted.
         */
        code: z.literal('reusedNonce').meta({
          description: 'A nonce this server has already accepted.',
        }),
      }),
      empty,
    ),
    z.intersection(
      object({
        /**
         * A timestamp outside the window of this server's synchronized clock.
         * The rejected nonce stays unrecorded.
         */
        code: z.literal('clockSkew').meta({
          description:
            "A timestamp outside the window of this server's synchronized clock.\nThe rejected nonce stays unrecorded.",
        }),
      }),
      object({
        /**
         * The server's clock in Unix seconds.
         */
        timestamp: literal_0
          .meta({
            description:
              'A CBOR integer whose JavaScript decoder may return a bigint.',
          })
          .meta({
            description: "The server's clock in Unix seconds.",
          }),
      }),
    ),
  ])
  .meta({
    id: 'Rejection',
    description: 'Why a server refused a client hello.',
  })

/**
 * Binary request proofs retain the generic commitment domain, not HTTP header framing.
 */
export const BinaryRequestProof: z.ZodObject<{
  commitment: typeof BinaryRequestCommitment
  signer: typeof literal_1
  signature: typeof literal_1
}> = /* @__PURE__ */ object({
  commitment: BinaryRequestCommitment,
  signer: literal_1.meta({
    description: 'An algorithm-tagged DER value carried as a byte string.',
  }),
  signature: literal_1.meta({
    description: 'An algorithm-tagged DER value carried as a byte string.',
  }),
}).meta({
  id: 'BinaryRequestProof',
  description:
    'Binary request proofs retain the generic commitment domain, not HTTP header framing.',
})

/**
 * Logical admission intent, independent of deployment prefixes.
 */
export const Target: z.ZodUnion<
  readonly [
    z.ZodLiteral<'rpc'>,
    z.ZodObject<{
      /**
       * Redemption of this continuation, not another known capability.
       */
      continuation: typeof Guid
    }>,
  ]
> = /* @__PURE__ */ z
  .union([
    z.literal('rpc').meta({
      description: 'The shared JSON-RPC channel.',
    }),
    object({
      /**
       * Redemption of this continuation, not another known capability.
       */
      continuation: Guid.meta({
        description:
          'Redemption of this continuation, not another known capability.',
      }),
    }).meta({
      description:
        'Redemption of this continuation, not another known capability.',
    }),
  ])
  .meta({
    id: 'Target',
    description:
      'Logical admission intent, independent of deployment prefixes.',
  })
export const Hello: z.ZodUnion<
  readonly [
    z.ZodIntersection<
      z.ZodObject<{ role: z.ZodLiteral<'client'> }>,
      z.ZodObject<{ ephemeral: typeof literal_1; target: typeof Target }>
    >,
    z.ZodIntersection<
      z.ZodObject<{ role: z.ZodLiteral<'server'> }>,
      z.ZodObject<{
        ephemeral: typeof literal_1
        clientHello: typeof literal_1
        temporary: z.ZodOptional<z.ZodBoolean>
      }>
    >,
    z.ZodIntersection<
      z.ZodObject<{
        /**
         * Unsigned server answer to a refused client hello.
         */
        role: z.ZodLiteral<'reject'>
      }>,
      z.ZodObject<{ reason: typeof Rejection }>
    >,
  ]
> = /* @__PURE__ */ z
  .union([
    z.intersection(
      object({ role: z.literal('client') }),
      object({
        ephemeral: literal_1.meta({
          description:
            'A binary byte string, without a text encoding or an integer-array fallback.',
        }),
        target: Target,
      }),
    ),
    z.intersection(
      object({ role: z.literal('server') }),
      object({
        ephemeral: literal_1.meta({
          description:
            'A binary byte string, without a text encoding or an integer-array fallback.',
        }),
        clientHello: literal_1.meta({
          description:
            'A binary byte string, without a text encoding or an integer-array fallback.',
        }),
        temporary: z.boolean().optional(),
      }),
    ),
    z.intersection(
      object({
        /**
         * Unsigned server answer to a refused client hello.
         */
        role: z.literal('reject').meta({
          description: 'Unsigned server answer to a refused client hello.',
        }),
      }),
      object({ reason: Rejection }),
    ),
  ])
  .meta({
    id: 'Hello',
  })
export const Message: z.ZodObject<{
  protocol: z.ZodString
  version: z.ZodInt
  hello: typeof Hello
}> = /* @__PURE__ */ object({
  protocol: z.string(),
  version: z.int(),
  hello: Hello,
}).meta({
  id: 'Message',
})
