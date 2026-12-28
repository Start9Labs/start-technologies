---
release-notes: false
---

- Kept runtime shutdown and restart RPCs unavailable until startup is ready, and prevented shutdown-status persistence from blocking accepted requests. Once shutdown or restart begins, further requests report the action already in progress.
- Rejected shutdown and restart during manual firmware updates, and kept accepted updates running when the caller disconnects.
- Stopped in-flight requests and ongoing package installs, updates, removals, rebuilds, shared-volume changes, disk formatting, backups, restores, and cleanup before unmounting storage during shutdown or restart, while keeping waiting CLI/API replies connected through service teardown. Package shutdown hooks retain access to ordinary effects.
- Kept slow WebSocket replies from holding up request cancellation during shutdown. Finished uninstall deletion that had already begun so service data is not left behind by a restart.
- Stopped shared-volume copies before releasing their mounts and backup locks. Left unfinished backup pruning for a later run and prevented backup-lock contention from blocking cleanup.
- Joined the formatter’s temporary mount setup/removal and interrupted overlay construction, including subcontainer volume layers, before shutdown. Kept queued volume-root permission changes on their original directory when the caller disconnects or shuts down.
- Preserved ownership and permission bits for copied backup files and directories.
