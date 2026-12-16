# patch-db

A database that tracks state updates as [RFC 6902 JSON Patches](https://tools.ietf.org/html/rfc6902). Enables observable, event-driven state management with a Rust backend and TypeScript client.

## Overview

patch-db stores your application state as a single JSON document. Instead of opaque writes, every mutation is recorded as a JSON Patch — a sequence of add/remove/replace operations. Subscribers receive only the patches relevant to the subtree they're watching, making it efficient for UIs that need to react to fine-grained state changes.

### Key properties

- **Event-sourced** — patches are the source of truth, not snapshots
- **Observable** — subscribers watch arbitrary subtrees via JSON Pointers and receive scoped patches in real time
- **Storage options** — the Rust backend supports in-memory databases or disk persistence with CBOR serialization, automatic compaction, and crash-safe backup files
- **Type-safe** — derive macros on the Rust side; generic type parameters and deep `watch$()` overloads on the TypeScript side
- **Immutable values** — the Rust side uses `imbl_value::Value` for efficient structural sharing

## Quick start

### Rust

Add to your `Cargo.toml`:

```toml
[dependencies]
patch-db = { path = "../patch-db/core" }
```

```rust
use patch_db::PatchDb;
use json_ptr::ROOT;

#[tokio::main]
async fn main() -> Result<(), patch_db::Error> {
    let db = PatchDb::open("my.db").await?;

    // Write a value
    db.put(&ROOT, &serde_json::json!({ "count": 0 })).await?;

    // Read it back
    let dump = db.dump(&ROOT).await;
    println!("revision {}: {}", dump.id, dump.value);

    // Subscribe to changes
    let mut watch = db.watch(ROOT.to_owned()).await;
    // watch implements Stream — use it with tokio, futures, etc.

    Ok(())
}
```

For an in-memory database, replace `PatchDb::open("my.db").await?` with
`PatchDb::in_memory()`. It starts with a null root at revision zero and uses the
same reads, mutations, subscriptions, and `TypedPatchDb` wrappers. Cloned handles
share state; separate calls create independent databases. State is discarded when
the last handle drops, without creating or accessing files.

### Bounded JSON subscriptions

`dump_and_sub_json(pointer, capacity)` atomically returns an encoded JSON dump and a bounded revision
stream. Pass a `NonZeroUsize` capacity measured in revisions; Tokio may round it up. The returned
`bytes::Bytes` buffers are shared: dumps are cached per pointer until any database revision, and each
scoped revision serializes once across all JSON subscribers at that pointer, including different
capacities. Send these buffers directly rather than serializing them again.

`JsonSubscriber::recv()` returns `Ok(None)` on closure or overflow. Overflow is terminal: obtain a
fresh dump and subscription rather than continuing with missing patches. Ordinary typed subscribers
and watches keep their existing unbounded behavior.

### Resuming subscriptions

`catch_up_and_sub(pointer, since)` returns the store's epoch, a `Catchup`, and a subscription. Given
`Some((epoch, id))` from an earlier call to the same open store, and an `id` the retained history of
1024 revisions still reaches, it replays the revisions after `id` scoped to `pointer`, followed by the
current revision id; otherwise it dumps. The epoch is random per open, so a cursor never resumes
against another store or a reopened one. `PatchDb::in_memory_at(value, revision, epoch)` instead
fixes the epoch and starting revision, and `put_at(pointer, value, id)` numbers each revision; a
database built that way resumes cursors issued by an earlier one that shared its epoch and ids. `catch_up_and_sub_json(pointer, since, capacity)` does the
same with a bounded JSON subscription, its dump being the shared buffer `dump_and_sub_json` returns.

### TypeScript

```typescript
import { PatchDB, Dump, Update } from 'patch-db'
import { Observable } from 'rxjs'

interface AppState {
  users: { [id: string]: { name: string; online: boolean } }
  settings: { theme: string }
}

// source$ delivers updates from the server (WebSocket, SSE, etc.)
const source$: Observable<Update<AppState>[]> = getUpdatesFromServer()

const db = new PatchDB<AppState>(source$)
db.start()

// Watch a deeply nested path — fully type-safe
db.watch$('settings', 'theme').subscribe(theme => {
  console.log('Theme changed:', theme)
})
```

## Rust reflection

The core crate's optional `reflect` feature enables `visit_rs::VisitFields`
for snapshot, revision and patch structs, plus `VisitVariants` for patch operations,
providing raw declaration facts and static traversal. RPC's `ts` + `patch-db` integration enables it and owns TypeScript
rendering and bridges. Dependency edges point from RPC to patch-db, not back to RPC.

## Further reading

- [ARCHITECTURE.md](ARCHITECTURE.md) — project structure, crate/package details, data flow, storage format
- [AGENTS.md](AGENTS.md) — environment setup, build commands, testing, code style

## License

MIT
