import assert from 'node:assert/strict'
import test from 'node:test'
import '@angular/compiler'
import { DOCUMENT, Injector } from '@angular/core'
import { WA_WINDOW } from '@ng-web-apis/common'
import { auth } from '@start9labs/start-core'
import { SESSION_PROFILE } from '@start9labs/start-core/osBindings/session-profile'
import { ReplaySubject } from 'rxjs'
import { webSocket } from 'rxjs/webSocket'
import './typescript-loader.mjs'
const { RpcSocketService } =
  await import('../src/services/rpc-socket.service.ts')
const { AuthKeyService, AUTH_SIGNING_HOST } =
  await import('../src/services/auth-key.service.ts')
const { RELATIVE_URL } = await import('../src/tokens/relative-url.ts')
const { RPC_CONSOLE_LOG_GLOBAL, RpcConsoleLog } =
  await import('../src/services/rpc-console-log.ts')
const { ServerIdentityService } =
  await import('../src/services/server-identity.service.ts')
const { SessionRejectedError } =
  await import('../src/services/session-websocket.ts')

for (const name of ['CloseEvent', 'ErrorEvent'])
  globalThis[name] ??= class extends Event {
    constructor(type, init = {}) {
      super(type)
      Object.assign(this, init)
    }
  }

class Socket extends EventTarget {
  static OPEN = 1
  static created
  bufferedAmount = 0
  readyState = 0
  closed = 0
  constructor(url) {
    super()
    this.url = url
    Socket.created.resolve(this)
  }
  close() {
    this.closed++
    this.readyState = 3
    this.dispatchEvent(new CloseEvent('close'))
  }
  send() {}
}

class MemoryStorage extends Map {
  getItem(key) {
    return this.get(key) ?? null
  }
  setItem(key, value) {
    this.set(key, String(value))
  }
  removeItem(key) {
    this.delete(key)
  }
}

function browserWindow(storage = new MemoryStorage()) {
  return { crypto, localStorage: storage }
}

function consoleLines(context) {
  const lines = []
  for (const level of ['log', 'warn'])
    context.mock.method(console, level, (message, value) =>
      lines.push({ level, message, value }),
    )
  return lines
}

async function fixture(context, window = browserWindow()) {
  const original = globalThis.WebSocket
  globalThis.WebSocket = Socket
  context.after(() => {
    globalThis.WebSocket = original
  })
  Socket.created = Promise.withResolvers()
  const key = await auth.generateAuthKey()
  const lease = {
    key,
    signer: auth.requestSigner(key),
    signal: new AbortController().signal,
  }
  let historyInjections = 0
  const injector = Injector.create({
    providers: [
      RpcConsoleLog,
      RpcSocketService,
      {
        provide: DOCUMENT,
        useValue: {
          location: { origin: 'https://server.test' },
          defaultView: window,
        },
      },
      { provide: WA_WINDOW, useValue: window },
      { provide: RELATIVE_URL, useValue: '/rpc/v1' },
      { provide: AUTH_SIGNING_HOST, useValue: 'server.test' },
      {
        provide: AuthKeyService,
        useValue: {
          lease: async () => lease,
          admissionLease: async () => lease,
        },
      },
      {
        provide: ServerIdentityService,
        useFactory: () => {
          historyInjections++
          return { observe: async () => {} }
        },
      },
    ],
  })
  const service = injector.get(RpcSocketService)
  context.after(() => {
    service.disconnect()
    injector.destroy()
  })
  return {
    service,
    lease,
    window,
    historyInjections: () => historyInjections,
  }
}
const body = '{"method":"echo","params":{}}'
const network = error => assert.equal(error.code, 0)

class LogicalSocket {
  static instances = []
  static temporary = false
  readyState = 0
  writes = []
  closed = 0
  constructor() {
    LogicalSocket.instances.push(this)
    queueMicrotask(() => {
      this.readyState = 1
      const event = new Event('open')
      Object.defineProperties(event, {
        peer: { value: `peer-${LogicalSocket.instances.indexOf(this)}` },
        temporary: { value: LogicalSocket.temporary },
        target: { value: this },
      })
      this.onopen?.(event)
    })
  }
  send(body) {
    this.writes.push(JSON.parse(body))
  }
  receive(body) {
    this.onmessage?.({ data: JSON.stringify(body) })
  }
  close() {
    this.closed++
    this.readyState = 3
    this.onclose?.({ wasClean: true })
  }
  fail(error = Error('transport')) {
    this.onerror?.(new ErrorEvent('error', { error }))
  }
}

async function streamFixture(context, window) {
  const result = await fixture(context, window)
  LogicalSocket.instances = []
  LogicalSocket.temporary = false
  const opened = new ReplaySubject(1)
  const subject = webSocket({
    url: 'ws://fixture',
    openObserver: { next: event => opened.next(event) },
    WebSocketCtor: LogicalSocket,
    serializer: value =>
      typeof value === 'string' ? value : JSON.stringify(value),
    deserializer: event => ({
      value: JSON.parse(event.data),
      bytes: new TextEncoder().encode(event.data).byteLength,
    }),
  })
  result.service.session = {
    signal: result.lease.signal,
    abort: new AbortController(),
    socket: subject,
    opened,
  }
  context.after(() => subject.unsubscribe())
  return result
}

const version = SESSION_PROFILE.transport.rpcStreamVersion
const tick = () => new Promise(setImmediate)

test('RPC console logging is off until enabled from the console global', async context => {
  const { service, lease, window } = await streamFixture(context)
  const lines = consoleLines(context)
  const pending = service.message(body, {}, lease)
  await tick()
  const socket = LogicalSocket.instances[0]
  socket.receive({ jsonrpc: '2.0', id: socket.writes[0].id, result: 'quiet' })
  await pending
  assert.deepEqual(lines, [])
  assert.equal(typeof window[RPC_CONSOLE_LOG_GLOBAL].enable, 'function')
})

test('enabled RPC console logging prints decrypted requests, replies and stream frames', async context => {
  const { service, lease, window } = await streamFixture(context)
  const lines = consoleLines(context)
  window[RPC_CONSOLE_LOG_GLOBAL].enable()
  lines.length = 0
  const call = service.message(
    '{"method":"server.echo","params":{"message":"hi"}}',
    {},
    lease,
  )
  const failed = service.message(
    '{"method":"auth.reset","params":{}}',
    {},
    lease,
  )
  const stream = service.stream('{"method":"db.subscribe","params":{}}', lease)
  await tick()
  const socket = LogicalSocket.instances[0]
  const [echo, reset, subscribe] = socket.writes
  socket.receive({ jsonrpc: '2.0', id: echo.id, result: 'hi' })
  const error = { code: 34, message: 'denied' }
  socket.receive({ jsonrpc: '2.0', id: reset.id, error })
  socket.receive({ jsonrpc: '2.0', id: subscribe.id, result: 'initial' })
  const item = { rpcstream: version, id: subscribe.id, result: 1, end: false }
  socket.receive(item)
  await call
  await failed
  await stream

  const forId = id =>
    lines.filter(line => line.message.includes(id.slice(0, 8)))
  const echoed = forId(echo.id)
  assert.deepEqual(
    echoed.map(({ level, value }) => [level, value]),
    [
      ['log', { message: 'hi' }],
      ['log', { jsonrpc: '2.0', id: echo.id, result: 'hi' }],
    ],
  )
  assert.match(echoed[0].message, /server\.echo →$/)
  assert.match(echoed[1].message, /server\.echo ← \d+ ms$/)
  assert.deepEqual(
    forId(reset.id).map(({ level, value }) => [level, value]),
    [
      ['log', {}],
      ['warn', { jsonrpc: '2.0', id: reset.id, error }],
    ],
  )
  assert.deepEqual(
    forId(subscribe.id).map(({ value }) => value),
    [{}, { jsonrpc: '2.0', id: subscribe.id, result: 'initial' }, item],
  )
})

test('disabling RPC console logging silences in-flight replies, stream frames and failures', async context => {
  const { service, lease, window } = await streamFixture(context)
  const lines = consoleLines(context)
  window[RPC_CONSOLE_LOG_GLOBAL].enable()
  const call = service.message(body, {}, lease)
  const pending = service.stream(body, lease)
  await tick()
  const socket = LogicalSocket.instances[0]
  const [request, stream] = socket.writes
  socket.receive({ jsonrpc: '2.0', id: stream.id, result: 'initial' })
  const { items } = await pending

  window[RPC_CONSOLE_LOG_GLOBAL].disable()
  lines.length = 0
  socket.receive({ jsonrpc: '2.0', id: request.id, result: 'private reply' })
  socket.receive({
    rpcstream: version,
    id: stream.id,
    result: 'private item',
    end: false,
  })
  assert.equal((await call).result, 'private reply')
  assert.deepEqual(await items.next(), { value: 'private item', done: false })
  const failed = items.next().catch(error => error)
  socket.fail()
  network(await failed)
  assert.deepEqual(lines, [])
})

test('enabling RPC console logging includes already-active replies, streams and failures', async context => {
  const { service, lease, window } = await streamFixture(context)
  const lines = consoleLines(context)
  const call = service.message(body, {}, lease)
  const pending = service.stream(body, lease)
  const failedCall = service.message(body, {}, lease).catch(error => error)
  await tick()
  const socket = LogicalSocket.instances[0]
  const [request, stream] = socket.writes
  socket.receive({ jsonrpc: '2.0', id: stream.id, result: 'initial' })
  const { items } = await pending
  assert.deepEqual(lines, [])

  window[RPC_CONSOLE_LOG_GLOBAL].enable()
  lines.length = 0
  const reply = { jsonrpc: '2.0', id: request.id, result: 'reply' }
  const item = { rpcstream: version, id: stream.id, result: 'item', end: false }
  socket.receive(reply)
  socket.receive(item)
  assert.equal((await call).result, 'reply')
  assert.deepEqual(await items.next(), { value: 'item', done: false })
  assert.deepEqual(
    lines.map(({ level, value }) => [level, value]),
    [
      ['log', reply],
      ['log', item],
    ],
  )

  lines.length = 0
  const failedStream = items.next().catch(error => error)
  socket.fail()
  network(await failedCall)
  network(await failedStream)
  assert.equal(lines.length, 2)
  for (const line of lines) {
    assert.equal(line.level, 'warn')
    assert.match(line.message, /transport failed \d+ ms$/)
  }
})

test('RPC console logging persists across page loads until disabled', async context => {
  const storage = new MemoryStorage()
  const first = await fixture(context, browserWindow(storage))
  const lines = consoleLines(context)
  first.window[RPC_CONSOLE_LOG_GLOBAL].enable()

  const { service, lease, window } = await streamFixture(
    context,
    browserWindow(storage),
  )
  lines.length = 0
  const logged = service.message(body, {}, lease)
  await tick()
  const socket = LogicalSocket.instances[0]
  socket.receive({ jsonrpc: '2.0', id: socket.writes[0].id, result: null })
  await logged
  assert.equal(lines.length, 2)

  window[RPC_CONSOLE_LOG_GLOBAL].disable()
  lines.length = 0
  const quiet = service.message(body, {}, lease)
  await tick()
  const next = LogicalSocket.instances.at(-1)
  next.receive({ jsonrpc: '2.0', id: next.writes.at(-1).id, result: null })
  await quiet
  assert.deepEqual(lines, [])
})

test('RPC console logging expires after 30 minutes by default, including across page loads', async context => {
  context.mock.timers.enable({ apis: ['Date'], now: 0 })
  const storage = new MemoryStorage()
  const first = await fixture(context, browserWindow(storage))
  const lines = consoleLines(context)
  first.window[RPC_CONSOLE_LOG_GLOBAL].enable()
  const { service, lease, window } = await streamFixture(
    context,
    browserWindow(storage),
  )
  const rpcLog = window[RPC_CONSOLE_LOG_GLOBAL]
  context.mock.timers.setTime(30 * 60_000 - 1)
  assert.equal(rpcLog.enabled, true)
  const pending = service.message(body, {}, lease)
  await tick()
  const socket = LogicalSocket.instances[0]
  context.mock.timers.setTime(30 * 60_000)
  assert.equal(rpcLog.enabled, false)
  lines.length = 0
  socket.receive({ jsonrpc: '2.0', id: socket.writes[0].id, result: null })
  await pending
  assert.deepEqual(lines, [])

  rpcLog.enable(5)
  context.mock.timers.setTime(35 * 60_000 - 1)
  assert.equal(rpcLog.enabled, true)
  context.mock.timers.setTime(35 * 60_000)
  assert.equal(rpcLog.enabled, false)
})

test('verified peer observation belongs to each operation, including reuse and authorization rejection, not startup transport', async context => {
  const { service, lease, historyInjections } = await streamFixture(context)
  const startup = service.message(body, {}, lease)
  await tick()
  const observed = []
  const normal = service.message(
    body,
    { openObserver: { next: event => observed.push(event.peer) } },
    lease,
  )
  assert.deepEqual(observed, ['peer-0'])
  assert.equal(historyInjections(), 0)
  const socket = LogicalSocket.instances[0]
  socket.receive({ jsonrpc: '2.0', id: socket.writes[0].id, result: 'startup' })
  socket.receive({
    jsonrpc: '2.0',
    id: socket.writes[1].id,
    error: { code: 34, message: 'not enrolled' },
  })
  await startup
  assert.equal((await normal).error.code, 34)
  assert.equal(socket.closed, 1)
  const fresh = service.message(
    body,
    { openObserver: { next: event => observed.push(event.peer) } },
    lease,
  )
  assert.deepEqual(observed, ['peer-0'])
  await tick()
  assert.deepEqual(observed, ['peer-0', 'peer-1'])
  const next = LogicalSocket.instances[1]
  next.receive({ jsonrpc: '2.0', id: next.writes[0].id, result: 'fresh' })
  await fresh
})

test('normal RPC and streams reject temporary peers before sending any payload', async context => {
  const { service, lease } = await streamFixture(context)
  LogicalSocket.temporary = true
  const observed = []
  const options = { openObserver: { next: event => observed.push(event) } }
  const denied = error => {
    assert.equal(error.code, 0)
    let cause = error
    while (cause.cause) cause = cause.cause
    assert.match(cause.message, /Temporary server identity/)
    return true
  }
  await assert.rejects(service.message(body, options, lease), denied)
  await assert.rejects(service.stream(body, lease, options), denied)
  assert.equal(LogicalSocket.instances.length, 2)
  for (const socket of LogicalSocket.instances) {
    assert.deepEqual(socket.writes, [])
    assert.equal(socket.closed, 1)
  }
  assert.deepEqual(observed, [])
})

test('a normal operation cannot adopt the temporary session of an allowed startup sibling', async context => {
  const { service, lease } = await streamFixture(context)
  LogicalSocket.temporary = true
  const startup = service.message(body, { allowTemporaryIdentity: true }, lease)
  await tick()
  const socket = LogicalSocket.instances[0]
  assert.equal(socket.writes.length, 1)
  await assert.rejects(
    service.message(body, {}, lease),
    error => error.code === 0,
  )
  await assert.rejects(service.stream(body, lease), error => error.code === 0)
  assert.equal(socket.writes.length, 1)
  assert.equal(socket.closed, 0)
  socket.receive({
    jsonrpc: '2.0',
    id: socket.writes[0].id,
    result: 'initializing',
  })
  assert.equal((await startup).result, 'initializing')
  assert.equal(socket.closed, 1)
})

test('canceling an operation before admission never observes its later peer', async context => {
  const { service, lease } = await streamFixture(context)
  const abort = new AbortController()
  const observed = []
  const operation = service.stream(body, lease, {
    signal: abort.signal,
    openObserver: { next: event => observed.push(event.peer) },
  })
  const rejected = assert.rejects(operation, { name: 'AbortError' })
  abort.abort()
  await rejected
  await tick()
  assert.deepEqual(observed, [])
})

test('typed initial/item/final values and metadata survive without canceling a sibling', async context => {
  const { service, lease } = await streamFixture(context)
  const pending = service.stream(body, lease)
  const sibling = service.message(body, {}, lease)
  await tick()
  const socket = LogicalSocket.instances[0]
  const [stream, call] = socket.writes
  assert.equal(stream.rpcstream, version)
  socket.receive({
    jsonrpc: '2.0',
    id: stream.id,
    result: 'initial',
    meta: { patchSequence: 11 },
  })
  socket.receive({
    rpcstream: version,
    id: stream.id,
    result: 'event',
    end: false,
  })
  socket.receive({ rpcstream: version, id: stream.id, result: 57, end: true })
  const response = await pending
  assert.equal(response.initial, 'initial')
  assert.deepEqual(response.meta, { patchSequence: 11 })
  assert.deepEqual(await response.items.next(), { value: 'event', done: false })
  assert.deepEqual(await response.items.next(), { value: 57, done: true })
  assert.equal(socket.closed, 0)
  assert.ok(socket.writes.some(value => value.close === stream.id))
  socket.receive({ jsonrpc: '2.0', id: call.id, result: 'sibling' })
  assert.equal((await sibling).result, 'sibling')
})

test('terminal application errors follow accepted items rather than becoming transport loss', async context => {
  const { service, lease } = await streamFixture(context)
  const pending = service.stream(body, lease)
  await tick()
  const socket = LogicalSocket.instances[0]
  const { id } = socket.writes[0]
  socket.receive({ jsonrpc: '2.0', id, result: null })
  socket.receive({ rpcstream: version, id, result: 'accepted', end: false })
  socket.receive({
    rpcstream: version,
    id,
    error: { code: 34, message: 'revoked' },
    end: true,
  })
  const { items } = await pending
  assert.deepEqual(await items.next(), { value: 'accepted', done: false })
  await assert.rejects(items.next(), error => error.code === 34)
})

test('aborting pending initialization and returning before first next dispose only their own IDs', async context => {
  const { service, lease } = await streamFixture(context)
  const abort = new AbortController()
  const pending = service.stream(body, lease, { signal: abort.signal })
  const rejected = assert.rejects(pending, { name: 'AbortError' })
  const sibling = service.stream(body, lease)
  await tick()
  const socket = LogicalSocket.instances[0]
  const [a, b] = socket.writes
  abort.abort()
  await rejected
  assert.ok(socket.writes.some(value => value.close === a.id))
  assert.equal(socket.closed, 0)
  socket.receive({ jsonrpc: '2.0', id: b.id, result: 'kept' })
  const response = await sibling
  assert.equal(response.initial, 'kept')
  await response.items.return(null)
  assert.ok(socket.writes.some(value => value.close === b.id))
  await tick()
  assert.equal(LogicalSocket.instances.length, 1)
})

test('transport loss cancels two established streams, pending initialization and a call without replay', async context => {
  const { service, lease } = await streamFixture(context)
  const a = service.stream(body, lease)
  const b = service.stream(body, lease)
  const pending = service.stream(body, lease).catch(error => error)
  const call = service.message(body, {}, lease).catch(error => error)
  await tick()
  const socket = LogicalSocket.instances[0]
  socket.receive({ jsonrpc: '2.0', id: socket.writes[0].id, result: null })
  socket.receive({ jsonrpc: '2.0', id: socket.writes[1].id, result: null })
  const first = (await a).items.next().catch(error => error)
  const second = (await b).items.next().catch(error => error)
  socket.fail()
  for (const result of await Promise.all([first, second, pending, call]))
    network(result)
  await tick()
  assert.equal(LogicalSocket.instances.length, 1)
  const abort = new AbortController()
  const fresh = service
    .stream(body, lease, { signal: abort.signal })
    .catch(error => error)
  await tick()
  assert.equal(LogicalSocket.instances.length, 2)
  abort.abort()
  assert.equal((await fresh).name, 'AbortError')
})

test("a server's rejection names its reason instead of the transport", async context => {
  const { service, lease } = await streamFixture(context)
  const call = service.message(body, {}, lease).catch(error => error)
  const other = service.message(body, {}, lease).catch(error => error)
  await tick()
  const rejected = new SessionRejectedError({ code: 'invalidSignature' })
  LogicalSocket.instances[0].fail(rejected)
  const failure = await call
  network(failure)
  assert.equal(failure.message, rejected.message)
  network(await other)
})

test('an unread burst survives while its sibling completes', async context => {
  const { service, lease } = await streamFixture(context)
  const pending = service.stream(body, lease)
  const sibling = service.message(body, {}, lease)
  await tick()
  const socket = LogicalSocket.instances[0]
  const [stream, call] = socket.writes
  socket.receive({ jsonrpc: '2.0', id: stream.id, result: null })
  const { items } = await pending
  for (let n = 0; n < 64; n++)
    socket.receive({ rpcstream: version, id: stream.id, result: n, end: false })
  socket.receive({ jsonrpc: '2.0', id: call.id, result: 'unblocked' })
  assert.equal((await sibling).result, 'unblocked')
  assert.equal(socket.closed, 0)
  assert.equal(
    socket.writes.some(value => value.close === stream.id),
    false,
  )
  for (let n = 0; n < 64; n++)
    assert.deepEqual(await items.next(), { done: false, value: n })
  socket.receive({
    rpcstream: version,
    id: stream.id,
    result: 'complete',
    end: true,
  })
  assert.deepEqual(await items.next(), { done: true, value: 'complete' })
})

test('a stream beyond its byte budget fails while its sibling completes', async context => {
  const { service, lease } = await streamFixture(context)
  const pending = service.stream(body, lease)
  const sibling = service.message(body, {}, lease)
  await tick()
  const socket = LogicalSocket.instances[0]
  const [stream, call] = socket.writes
  socket.receive({ jsonrpc: '2.0', id: stream.id, result: null })
  const { items } = await pending
  const text = '😀'.repeat(SESSION_PROFILE.transport.maxIncomingBytes / 8)
  for (let n = 0; n < 2; n++)
    socket.receive({
      rpcstream: version,
      id: stream.id,
      result: text,
      end: false,
    })
  await assert.rejects(
    items.next(),
    error => error.code === SESSION_PROFILE.transport.rpcStreamCancelledCode,
  )
  assert.equal(socket.closed, 0)
  socket.receive({ jsonrpc: '2.0', id: call.id, result: 'unblocked' })
  assert.equal((await sibling).result, 'unblocked')
})

test('an ordinary per-call deadline cancels only its ID and ignores late replies on the live session', async context => {
  const { service, lease } = await streamFixture(context)
  const sibling = service.message(body, {}, lease)
  const expired = service
    .message(body, { timeout: 10 }, lease)
    .catch(error => error)
  await tick()
  const socket = LogicalSocket.instances[0]
  const [kept, canceled] = socket.writes
  network(await expired)
  assert.deepEqual(
    socket.writes.filter(value => value.close === canceled.id),
    [{ rpcstream: version, close: canceled.id }],
  )
  for (const response of [
    { jsonrpc: '2.0', id: canceled.id, result: 'late' },
    {
      jsonrpc: '2.0',
      id: canceled.id,
      error: { code: 34, message: 'late rejection' },
    },
    { rpcstream: version, id: canceled.id, result: 'late item', end: false },
  ])
    socket.receive(response)
  assert.equal(socket.closed, 0)
  const fresh = service.message(body, {}, lease)
  const current = socket.writes.at(-1)
  assert.notEqual(current.id, canceled.id)
  socket.receive({ jsonrpc: '2.0', id: current.id, result: 'fresh' })
  assert.equal((await fresh).result, 'fresh')
  socket.receive({ jsonrpc: '2.0', id: kept.id, result: 'kept' })
  assert.equal((await sibling).result, 'kept')
  assert.equal(LogicalSocket.instances.length, 1)
})

test('a stream initialization deadline closes only its own ID', async context => {
  const { service, lease } = await streamFixture(context)
  const sibling = service.message(body, {}, lease)
  const expired = service
    .stream(body, lease, { timeout: 10 })
    .catch(error => error)
  await tick()
  const socket = LogicalSocket.instances[0]
  const [call, stream] = socket.writes
  network(await expired)
  assert.ok(socket.writes.some(value => value.close === stream.id))
  assert.equal(socket.closed, 0)
  socket.receive({ jsonrpc: '2.0', id: call.id, result: 'survived' })
  assert.equal((await sibling).result, 'survived')
})

test(
  'disconnect aborts every pending RPC and the next call opens a fresh socket',
  { timeout: 3000 },
  async context => {
    const { service, lease } = await fixture(context)
    const first = service.message(body, {}, lease).catch(error => error)
    const second = service.message(body, {}, lease).catch(error => error)
    const socket = await Socket.created.promise
    service.disconnect()
    network(await first)
    network(await second)
    assert.ok(socket.closed)
    Socket.created = Promise.withResolvers()
    const next = service.message(body, {}, lease).catch(error => error)
    const fresh = await Socket.created.promise
    assert.notEqual(fresh, socket)
    service.disconnect()
    network(await next)
  },
)

test(
  'a probe deadline cancels its request; outage teardown also aborts a held sibling',
  { timeout: 3000 },
  async context => {
    const { service, lease } = await fixture(context)
    const probe = service
      .message(body, { timeout: 20 }, lease)
      .catch(error => error)
    const sibling = service.message(body, {}, lease).catch(error => error)
    const socket = await Socket.created.promise
    network(await probe)
    assert.equal(socket.closed, 0)
    service.disconnect()
    network(await sibling)
    assert.ok(socket.closed)
  },
)

test(
  'DOM continuation sockets retain caller event handlers and close ownership',
  { timeout: 3000 },
  async context => {
    const { service } = await fixture(context)
    const socket = service.openSocket('continuation')
    const closed = Promise.withResolvers()
    socket.onclose = event => closed.resolve(event)
    const native = await Socket.created.promise
    assert.match(native.url, /\/rpc\/v2\/continuation$/)
    socket.close()
    await closed.promise
    assert.ok(native.closed)
  },
)
