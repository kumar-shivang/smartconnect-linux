# Writing to the phone mount

## What

`smartconnect-files mount` is writable by default (`--read-only` to opt out), and `put` copies one
file to the phone without mounting.

## How

- `files/src/fuse.rs` implements create (NFS CREATE GUARDED with the requested mode), write (WRITE
  FILE_SYNC), setattr (size and mode only), mkdir, unlink/rmdir (REMOVE/RMDIR), rename and no-op
  flush/fsync. NFS statuses map to errnos (`errno()`).
- The inode table learns about changes: `forget` on remove, `rename` moves the `(parent, name)`
  key so the same inode keeps its handle.
- `files/src/nfs.rs` `put_file` is the same CREATE + WRITE without FUSE.

## Why

- A first probe (`put` of a 30-byte file, read back with `get`) showed the phone accepts writes on
  the ordinary connection; the `nfs_dependency` bit-16 "data channel" the notes worried about was
  not needed.
- FILE_SYNC on every write keeps flush/fsync trivial and nothing pending if the link drops; it's
  slower than UNSTABLE + COMMIT. Switching is the follow-up if big copies feel slow.
- GUARDED create: the kernel only calls create for names that don't exist; GUARDED makes a race an
  `EEXIST` instead of silently reusing a file.
- Times and owners aren't sent: the phone sets them, and `DefaultPermissions` already checks access
  on the PC side against the attributes the phone reports.

## Verified

On a motorola edge 70 max: mkdir, copying a 300 KB random file in (byte-identical on read-back),
overwriting with longer text, rename, rm, rmdir.
