---
release-notes: false
---

- Reject invalid encrypted-admission CBOR representations before native or browser field interpretation.

- Encrypt browser and CLI RPC, including anonymous setup and loopback local-token access, after signed ephemeral-DH admission, streaming responses over the same encrypted connection, while preserving HTTP/header compatibility and reconnect behavior.
- Send first-time and flash passwords inside encrypted RPC without an extra password envelope; retain legacy HTTP/JWE and NDJSON setup compatibility.
- Report interrupted flash observations as errors rather than leaving the wizard stalled, without aborting accepted firmware writes.
- Establish CLI connections on the first call and reuse them for subsequent calls without silently repeating a possibly executed request.
- Detect firmware changes through authenticated reply metadata and verify the requested version before reporting recovery from an interrupted update.
- Remember the browser's verified server identity and warn on changes without blocking the connection, with fingerprint details for verification.
- Persist the server's handshake signing key in the authentication PatchDB retained during sysupgrade.
- Cancel pending device-key acquisition and enrollment across logout, replacement and rollback.
- Bound replay-cache memory when clock synchronization is unavailable.
- Preserve request IDs on middleware errors and consecutive browser RPC calls as prior connections finish closing.
- Reject unsupported parameter shapes without dropping an authenticated connection.
- Keep encrypted browser RPC available over HTTP/2 connections.
- Cancel timed-out or disposed WebSocket requests without interrupting sibling calls, and release pending handlers when the socket closes.
- Log decrypted browser RPC requests and replies to the developer console for 30 minutes after `rpcLog.enable()`, or a chosen number of minutes, until it expires or `rpcLog.disable()`.
- Stream update progress and live logs over the encrypted RPC session instead of separate continuation sockets, in the web interface and the CLI's `system update`, ending log follow and update observation when the requesting key is revoked; older clients keep the GUID WebSocket.
- Sign the browser's encrypted RPC connection with the router's clock when this device's clock is wrong, so the web interface and first-time setup still work.
- Tell the web interface why the router refused an encrypted connection, so it shows the reason instead of a generic transport failure.
