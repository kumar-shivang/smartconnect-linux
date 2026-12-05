# Phone-file mount shutdown deadline

## What

A mount helper remained alive with its FUSE connection open after SIGTERM during a copy
([issue #1](https://github.com/kumar-shivang/smartconnect-linux/issues/1)). Signal-triggered
shutdown now gives graceful teardown up to five seconds. A second shutdown signal can
skip that wait.

## How

`files/src/fuse.rs` runs the unmount on a worker. The signal thread can wait independently,
using a monotonic deadline and a timed wait for a second signal. On timeout, it exits the
process without running userspace exit handlers; Linux can close the helper's FUSE handles.
The normal exit status is preserved if the session returns before the deadline, and an
interrupted or timed-out shutdown uses the conventional signal-based exit code.
The unmount path no longer issues a FUSE `statfs` or a second path-based unmount after
fuser reports success. It retains lazy detach as a fallback if fuser returns an error.

## Why

A particular kernel syscall was suspected but not identified. The bounded exit addresses
the observed failure to shut down without assuming which syscall blocked. More FUSE
workers or a rework of the serialized NFS/TLS connection would not substitute for a
deadline and are outside this fix.

The subprocess regressions send real signals and exercise successful unmount, a
permanently blocked unmount, a second signal, and a signal before a mount is active.
They do not need a phone or a FUSE device. The original phone/kernel report still
requires a hardware retest with a copy in flight.
