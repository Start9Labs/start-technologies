# Automatic backups implementation plan

The goal is to keep the protection a user chose across failed saves, service updates and restarts. This plan covers the review of `feat/auto-backups` at `af8c679b05` against Start9 master `edf3a3f65c`.

## 1. Integrate master and correct release metadata

- Resolve the nine conflicts locally. Preserve upstream's shared-volume grant revocation on full removal and its keep-data behavior. Reconcile affected schedules in the same database transaction.
- Keep the published 0.4.3 migration intact. Move legacy disk target conversion into 0.4.4 after 0.4.3.1. Exercise upgrades from both predecessors and preserve unrelated data.
- Align the OS manifests, lockfiles, release links and generated artifacts. Keep CLI 3.1.0 and SDK 5.1.0 if the upstream tag checks agree. Preserve the deletion of the released backups-page fragment and fold the new history behavior into the automatic backups entry.

## 2. Make retention changes reliable

- Move schedule edits and confirmed history changes into one coordinated backend operation. Check every removal against the mounted target before persisting anything. Preserve independent shared policies and CLI overrides.
- Ensure failed updates can be retried after reloading. Test a two-service edit with a rejected second change and a successful retry. Verify the effective history policies.
- Enforce the target-wide metadata limit when proposing retention and before publishing any metadata. Include existing archives and other services. Keep the previous metadata readable on failure. Test boundary sizes and large hourly histories.
- Evaluate partitioning history by service for longer-term scale. A format migration must preserve existing readers and include recovery and rollback tests.

## 3. Make scheduled attempts recoverable

- Distinguish updating services from removed services. Defer affected runs or report a retryable failure, preserving future occurrences. Cover single-service and mixed jobs.
- Persist an attempt together with the occurrence claim. Reconcile an interrupted preflight once after restart, including activity, job status and notification. Exercise catch-up and immediate runs.

## 4. Protect credentials and schedule membership

- Use hidden prompts and separate environment variables for current and original credentials throughout the new CLI. Verify CLI argument parsing, help, documentation and generated man pages.
- Resolve the new-service recommendation before dispatching a first backup. Dismiss recommendations without changing existing memberships. Test both workflows.
- Keep card spacing local to backups and remove the unrelated global styling change.

## 5. Verification and handoff

- Regenerate Rust-derived TypeScript, MCP and manual pages. Rebuild consumers and run backend, web, SDK, runtime, filesystem, documentation, formatting and release checks.
- Check the final merge against upstream and record tests and limitations. Keep the branch local.
- On a disposable StartOS server, verify a scheduled backup and restore, interrupted preflight, a service update during scheduling, password rotation and retention across reconnect. Use a dedicated test target. Record actual results separately from automated checks.

## Implementation decisions

- A scheduled occurrence and its running activity now share one database mutation. Startup reconciliation marks an interrupted preflight failed exactly once. An updating service stays in the selected set and receives a failed item report. Other ready services can finish.
- Schedule edits carry the checkpoint IDs approved for each history. The server verifies the complete batch against the mounted target, atomically replaces the target metadata, then removes unreferenced files. Job settings and refreshed histories are saved together in the local database. The target and database are separate stores. After an interruption, the target is authoritative for retained checkpoints and their policy. Reload the history and retry the edit if its schedule settings did not persist.
- The current format keeps a single encrypted history file. The projection includes the encoded history, reserves 1 KiB per future checkpoint and allows for promotion before pruning. Every write also checks the actual serialized length against the 64 MiB read limit. A per-service format would need a versioned index, a crash-safe conversion and rollback support for older restore tools. Defer that format change until those readers can migrate together.
- Creating a schedule resolves the recommendation only if the reviewed service is included. Dismissal removes the recommendation and leaves every existing schedule unchanged.
- Interactive CLI operations use hidden prompts. Automation can provide the current master password through `BACKUP_MASTER_PASSWORD`, the original password through `OLD_BACKUP_PASSWORD`, and a discovery or restore credential through `BACKUP_PASSWORD`. Prefer prompts on shared machines. Protect any process environment containing credentials.

## Verification record

- Release checks against Start9's upstream tags passed for StartOS 0.4.4, CLI 3.1.0 and SDK 5.1.0. The fork has no release tags. The StartOS book, shell tests, 205 release-tooling tests, release image tests and APT publishing fixture passed.
- TypeScript bindings, the MCP catalog and man pages were regenerated. All 550 shared TypeScript core tests, 465 SDK tests and 43 container runtime tests passed. The parallel SDK run warned about a worker shutdown. The serial open-handle diagnostic exited successfully, as did the isolated 52 backup and file-write tests.
- Bisq, Bunker46, Seerr and UTXOracle gained no type errors against SDK 5.0.1.
- The full web check passed, including 378 StartOS UI tests. Production UI and setup builds passed with CommonJS warnings. The UI initial bundle was 3.01 MB against a 2 MB warning threshold and 5 MB error threshold. Playwright verified navigation and no horizontal overflow on both Backups pages with local mocks at 390 and 1280 pixels.
- All 146 non-mount filesystem tests passed. The test environment lacks `/dev/fuse`, so the 65 mount tests were excluded. No disposable StartOS server or backup target was selected for live verification. The server scenarios in step 5 remain unverified.
- The backend rerun passed 2,187 start-core tests, 33 exver tests, three conversion-worker tests and four manual-page generators. The suite marked 43 core tests ignored. The migration tests cover both maintenance versions and the full migration list from 0.4.0.5. The full repository formatting check passed.
- Local merge `fe55763f67` includes upstream `edf3a3f65c`. No branch was pushed and no live system was changed.
