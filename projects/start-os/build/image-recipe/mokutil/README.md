# Native MOK request ownership

The separate GPL mokutil executable owns EFI signature-list framing, certificate
inspection, password encoding and variable access. The image installer rebuilds
the matching authenticated Debian source through `../with-debian-source`; Rust
never links these sources. The installed corresponding-source archive includes
the patch, native Debian build files, component revision and exact Start9 build
and source-acquisition scripts. Additional source indexes are optional for
binary-only repositories; the exact requested source package and version remain
required, with native APT authentication unchanged.

`--test-import certificate.der` observes byte-identical membership in `MokNew`,
independently of enrolled and blocked keys. It validates the entire native
signature-list framing first. Exit 1 means pending, 0 absent, and 255 a read or
format error; successful observations emit no output. StartOS consumes this under
its MOK lease to distinguish live FDE authentication ownership from abandoned intent.

`--refresh-import-auth` retains the complete opaque pending request while
refreshing its native authentication. Exit 0 means refreshed, 1 absent, and 255
an error. Absence emits no output and changes no variable, including a preexisting
reset request; an absent queue cannot create lone reset authentication. Empty or
unreadable requests reject before authentication changes. The coordinator can
hand remaining requests to another credential without importing another subject.
`--cancel-import certificate.der` removes
all byte-identical pending X509 entries for that certificate. Other entries,
signature headers, opaque lists and variable attributes survive unchanged.
Authentication remains unchanged while request bytes remain. An empty result
retires authentication before the pending request through the shared native
request-removal owner. A failed authentication deletion leaves the request
unchanged; a failed request deletion leaves it without authentication. This
ordering excludes an intermediate authenticated reset request. Enrolled keys
and source certificate/private-key files survive.
Absence succeeds without changing shared authentication.

The caller must exclude concurrent request writers and keep the certificate
stable through completion. StartOS's `util::mok::MokRequest` holds the existing
inherited file-lease primitive over managed host reservation checks and native
submissions. Init/install/shadow/FDE inputs share that host owner; certificate
roots do not select a different lease. The owner-only
`/run/startos-mok-request.lock` stays in place through the OS boot. Native child
descriptors retain admission after parent teardown. Manual/external writers must
cooperate with that same lease; the application guard alone excludes none of them.
A failure is not a rollback receipt: authentication may retire while the request
remains. The application coordinator owns
observation, retry, shared-authentication ownership and authority-record retirement.
The native operation alone is not that lifecycle or an activation receipt.

The existing inverse-request path shares the same removal owner. Native list
construction exposes every X509 entry; raw mutation validates complete framing
before firmware writes. Hash updates retain the original raw prefix/suffix rather
than reconstructing opaque lists from interpreted nodes.

## Component fixtures

`make start-os-mokutil-test` builds the image's package through its ordinary
installer and exercises the actual CLI, OpenSSL and libefivar in a read-only,
network-isolated container without capabilities. Its private tmpfs permits the
installer's test-only executable boundary fixtures. The ordinary Dockerfile
includes a binary-only flat APT repository without a source index. Its installer
fixture verifies native source acquisition, rejection of an unavailable source
version, exact package/source restoration after failure, retry and completed-stage
reuse. The account/kiosk fixtures remain alongside it.

A retained authentication-only predecessor's corresponding source can instead be
placed at `target/mokutil-source/startos-source.tar.gz`, then consumed with:

```sh
MOKUTIL_DOCKERFILE=projects/start-os/build/tests/mokutil-retained.Dockerfile \
MOKUTIL_IMAGE_ID_FILE=target/mokutil-test-image make start-os-mokutil-test
```

That fixture checks the predecessor's upstream package version against installed
Debian metadata, unapplies its patch through quilt, and calls the same production
package builder with the replacement patch. It acquires build dependencies, not
another package source. The runtime stage contains no added build dependencies.
`DOCKER_DEFAULT_PLATFORM=linux/arm64` builds and executes its AArch64 counterpart.

Both fixtures use libefivar's `EFIVARFS_PATH` alternate directory. Regular files
retain stale tails after shorter writes, unlike efivarfs variable replacement.
The test-only `mokutil-file-fixture.c` adapter can deny unlink of one exact path
and truncates successful,
non-append regular-file writes beneath that directory to the actual write end.
For interruption tests, `MOKUTIL_FIXTURE_GATE_PATH` and
`MOKUTIL_FIXTURE_GATE_OPERATION` (`write` or `unlink`) select one completed
operation beneath the alternate backend. `MOKUTIL_FIXTURE_GATE_DIRECTORY`
contains a `release` FIFO with a controller-held endpoint. After the native
operation succeeds, the adapter creates `ready`, then waits up to 30 seconds
for one release byte. Native SIGKILL tests cover authentication retirement,
surgical request rewrite and authentication replacement before command return,
with unchanged unrelated requests and idempotent retries. The gate does not
model interruption within a syscall or a durable EFI write.
It interprets no signature, authentication or request bytes. The native library
still owns access, identity checks, reads, mutation packets and deletion.
This models replacement length, not EFI atomicity, firmware enrollment, Secure
Boot or concurrent-writer exclusion. No real firmware variables are touched.
