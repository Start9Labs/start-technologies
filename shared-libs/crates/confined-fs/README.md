# confined-fs

Directory handles whose operations never follow a symbolic link or leave the
directory, and that refuse to open anything but a regular file for I/O.

Paths resolve with `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)` relative
to the handle. Files are located with `O_PATH`, checked to be regular, and only
then reopened for reading or writing, so a device node or FIFO in the tree is
never opened. Name operations (`rename`, `unlink`, `mkdir`) act on the final
component inside a parent resolved the same way.
