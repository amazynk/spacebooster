# `unsafe` in fastwalk

fastwalk is the only crate in the Spacebooster workspace allowed to use `unsafe`. Everything
else is `#![forbid(unsafe_code)]` through the workspace lints.

## Rules

- `unsafe_code = "deny"` crate-wide. Each function that needs it carries its own
  `#[allow(unsafe_code)]`, so a new `unsafe` block anywhere else fails the build.
- Every `unsafe` block has a `// SAFETY:` comment (`clippy::undocumented_unsafe_blocks` is
  `deny`) and does one unsafe operation (`clippy::multiple_unsafe_ops_per_block`).
- Descriptors cross function boundaries as `File`, `OwnedFd` or `BorrowedFd`, never as bare
  integers, so a wrapper can't be handed a closed or foreign descriptor (I/O safety).
  Directories are opened with `std::fs::OpenOptions` (`O_DIRECTORY`, `O_CLOEXEC`) and closed by
  `Drop`; there is no hand-written `open`/`close`.
- What the native walkers report is checked against the safe `std::fs` fallback walker by a
  property test (`tests/walkers_agree.rs`): random trees with sparse files, hard links,
  symlinks, wide directories and odd names must produce the same directories and the same
  (path, allocated size, kind, mtime) for every file.

## Inventory

Also, outside the walkers: `src/priority.rs`, `background_priority` (macOS and Linux), one
`unsafe` block per platform to lower the calling thread's priority
(`pthread_set_qos_class_self_np(QOS_CLASS_UTILITY)`, `setpriority(PRIO_PROCESS, 0, 10)`): no
pointers, and a failure leaves the thread as it was.

20 `unsafe` blocks in 13 functions. "Platform" is where the code is compiled; Linux CI runs the
io_uring and fstatat walkers, macOS CI the getattrlistbulk and fstatat walkers, Windows CI the
FindFirstFileExW walker, each through the property test.

### Linux (glibc): `src/linux/`

| Where | Operation | Why it's needed | Why it's sound |
|---|---|---|---|
| `getdents.rs` `read` | `syscall(SYS_getdents64, fd, buf, len)` | One syscall returns a whole buffer of directory entries with `d_type`, so files and directories are told apart without a `stat` each. libc has no wrapper. | The kernel writes at most `len` bytes into `buf`, an exclusively borrowed, initialised `[u8]` of that length. `fd` is a `BorrowedFd`, open for the call; a non-directory gives `ENOTDIR`. Records are decoded with bounds-checked slice reads, never cast to a struct. |
| `iouring.rs` `zeroed_statx` | `mem::zeroed::<libc::statx>()` | Output slots for the kernel to fill. | `statx` is `#[repr(C)]` integers and integer arrays; all-zero is a valid value. |
| `iouring.rs` `StatBatcher::push_statx` | `SubmissionQueue::push(&sqe)` for `IORING_OP_STATX` | Batches up to `queue_depth` `statx` calls into one `io_uring_enter`, the main reason the Linux walker is fast. | The SQE points at a NUL-terminated name in `name_buf` and at `statx_bufs[idx]`. Neither `Vec` is cleared, resized or dropped until `statx_at_mixed` has reaped every completion it submitted. `io_uring_enter` is retried on `EINTR` (always) and on `EAGAIN`/`EBUSY` (bounded). If it fails for good with ops in flight, both buffers are moved into a process-wide `RETIRED` list and never freed, the batcher is marked broken, and the thread cache replaces it, so the kernel can never write into freed memory and stale completions never reach a new batch. `user_data` is the slot index. The directory fd is borrowed for the whole call. |

Before this audit the batch returned early on any `io_uring_enter` error, leaving ops in flight
that could write into buffers reused or freed by the next batch; the retry/retire logic above
fixes that. The name pointer is now taken from a bounds-checked slice instead of
`ptr::add`, and `open`/`close` of directories moved to `std::fs::File`.

### Every Unix: `src/bsd/mod.rs` (fstatat walker)

Used by `fastwalk::walk` where there is no batched fastpath (BSDs, musl Linux). Also built on
glibc Linux and macOS, where the property test runs it.

| Where | Operation | Why it's needed | Why it's sound |
|---|---|---|---|
| `DirStream::open` | `fdopendir(fd)` | `readdir` needs a `DIR*`; opening it from our descriptor keeps `fstatat` anchored to the same directory. | `fd` is an open directory descriptor just released from a `File`; on success the stream owns it and `closedir` (in `Drop`) closes it. |
| `DirStream::open` | `OwnedFd::from_raw_fd(fd)` | Close the descriptor when `fdopendir` fails. | On failure `fdopendir` doesn't take ownership, so `fd` is still ours alone and is closed once. |
| `DirStream::fd` | `dirfd(dirp)` | The stream's descriptor, for `fstatat`. | `dirp` is open until `Drop`. |
| `DirStream::fd` | `BorrowedFd::borrow_raw(fd)` | Hand the descriptor out with I/O safety. | It stays open until `closedir` in `Drop`, i.e. for the lifetime of `&self` the borrow is tied to. |
| `DirStream::next_name` | `readdir(dirp)` | Enumerate entries. | `dirp` is open and `DirStream` isn't `Send`, so only its own thread uses it. |
| `DirStream::next_name` | `&(*entry).d_name` | Read the entry. | A non-null `readdir` result is valid until the next `readdir`/`closedir` on the stream, which can't happen while `&mut self` is held. |
| `DirStream::next_name` | `CStr::from_ptr(d_name)` | The name ends at its NUL. | `d_name` is NUL-terminated within the array. The name is copied out before returning. |
| `Drop for DirStream` | `closedir(dirp)` | Release the stream and its descriptor. | `Drop` runs once; nothing else closes it. |
| `lstat_at` | `fstatat(dir, name, &mut st, AT_SYMLINK_NOFOLLOW)` | Metadata relative to the open directory, without following symlinks. | `name` is a `&CStr`, `st` a `MaybeUninit<stat>` valid for one write, `dir` a `BorrowedFd`. |
| `lstat_at` | `MaybeUninit::assume_init` | Read the result. | Only after `fstatat` returned 0, i.e. filled the whole struct. |

### macOS: `src/macos/getattrlistbulk.rs`

| Where | Operation | Why it's needed | Why it's sound |
|---|---|---|---|
| `call` | `getattrlistbulk(fd, &attrs, buf, len, 0)` | Names, types, sizes and times for many entries per syscall. | The kernel reads the `#[repr(C)]` `attrlist` and writes at most `len` bytes into `buf`, an exclusively borrowed, initialised `[u8]`. `fd` is a `BorrowedFd`. The packed records are decoded by `parser.rs` with bounds-checked reads only. |

### Windows: `src/windows/findfile.rs`

| Where | Operation | Why it's needed | Why it's sound |
|---|---|---|---|
| `FindHandle::open` | `mem::zeroed::<WIN32_FIND_DATAW>()` | Output struct for the API. | `#[repr(C)]` integers, `FILETIME`s and `u16` arrays; all-zero is valid. |
| `FindHandle::open` | `FindFirstFileExW(pattern, FindExInfoBasic, &mut data, FindExSearchNameMatch, null, FIND_FIRST_EX_LARGE_FETCH)` | Enumerate with sizes and times in one call per batch; `LARGE_FETCH` and `InfoBasic` skip work we don't need. | `pattern` is a NUL-terminated UTF-16 string with no interior NUL (checked, else `ERROR_INVALID_NAME`) that outlives the call; the API writes one `WIN32_FIND_DATAW` to `data`; the filter must be null for name matching. |
| `FindHandle::open`, `FindHandle::next` | `GetLastError()` (2 blocks) | Error code after a failed call. | Reads a thread-local value; no preconditions. |
| `FindHandle::next` | `FindNextFileW(handle, &mut data)` | Next entry. | `handle` is open until `Drop`; `data` is exclusively borrowed. |
| `Drop for FindHandle` | `FindClose(handle)` | Release the search handle. | Owned by the `FindHandle`; `Drop` runs once. |

## Adding `unsafe`

Put it in a small function with `#[allow(unsafe_code)]`, one operation per block, a
`// SAFETY:` comment that names each precondition and why it holds, and a row in the table
above. If it changes what a walker reports, the property test should be able to see it.
