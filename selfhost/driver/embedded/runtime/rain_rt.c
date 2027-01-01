// The Rain runtime for native builds: the allocator interface, strings,
// buffered output, number formatting, the call stack used for panic
// reports, and panics.
//
// Compiled from this file by `rain build` (it is embedded in the compiler)
// and linked into every native binary, dev builds and release builds
// alike, which must print the same output and the same panic reports. It
// was written to behave exactly like the MIR interpreter that ran dev mode
// until 2026-11-01 (tag `interpreter-final`); comments that say "as the
// interpreter does" are about that.

#define _DEFAULT_SOURCE
#define _DARWIN_C_SOURCE

// `rain build --target wasm32-wasi` (SPEC §13): one thread, no fibers,
// sockets, processes or signals; files, clocks and the environment go
// through WASI.
#if defined(__wasi__)
#define RAIN_WASM 1
#else
#define RAIN_WASM 0
#endif

// `rain build --target ...-windows-gnu`: for now one
// thread, as on WASM; each phase of the plan adds what it lists.
#if defined(_WIN32)
#define RAIN_WINDOWS 1
#else
#define RAIN_WINDOWS 0
#endif

// No fibers, sockets, processes or signals: the parts of this file that
// need them are left out, and the driver reports programs that use them
// (E0910).
#define RAIN_ONE_THREAD (RAIN_WASM || RAIN_WINDOWS)

#if defined(__ARM_NEON) && defined(__aarch64__)
#include <arm_neon.h>
#endif
#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <dirent.h>
#include <sys/stat.h>
#if defined(__APPLE__)
#include <sys/random.h>
#endif
#include <time.h>
#include <unistd.h>
#if RAIN_WINDOWS
#define WIN32_LEAN_AND_MEAN
#undef _WIN32_WINNT
#define _WIN32_WINNT 0x0A00  // Windows 10
#undef NTDDI_VERSION
#define NTDDI_VERSION NTDDI_WIN10_RS5
#include <windows.h>
#include <bcrypt.h>
#include <io.h>
#include <process.h>
#include <tlhelp32.h>
#include <winioctl.h>
#include <winternl.h>
#endif
#if RAIN_ONE_THREAD
// One thread: locks do nothing, and on WASM thread-locals are plain
// globals. (On Windows the program runs on a thread of its own, for its
// stack, while the main one waits: see `main`.)
#if RAIN_WASM
#define _Thread_local
#endif
typedef int pthread_mutex_t;
typedef int pthread_once_t;
#define PTHREAD_MUTEX_INITIALIZER 0
#define PTHREAD_ONCE_INIT 0
#define pthread_mutex_lock(m) ((void)(m))
#define pthread_mutex_unlock(m) ((void)(m))
#define pthread_mutex_init(m, a) ((void)(m))
#define pthread_once(o, f) (*(o) ? (void)0 : (*(o) = 1, (f)()))
#else
#include <arpa/inet.h>
#include <dlfcn.h>
#include <setjmp.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <pthread.h>
#include <signal.h>
#if defined(__APPLE__)
#include <sys/ucontext.h>
#else
#include <ucontext.h>
#endif
#if defined(__APPLE__)
#include <os/lock.h>
#endif
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#if defined(__APPLE__) || defined(__FreeBSD__)
#include <sys/event.h>
#define RAIN_KQUEUE 1
#else
#include <sys/epoll.h>
#include <poll.h>
#include <sys/eventfd.h>
#include <sys/syscall.h>
#include <sched.h>
#define RAIN_KQUEUE 0
#endif
#endif

#if RAIN_WINDOWS
static void out_of_memory(void);

// Errors from Win32 calls, as the `errno` values std/os understands; one it
// doesn't list is EINVAL, as in Microsoft's C runtime.
static int win_errno(DWORD e) {
  switch (e) {
  case ERROR_SUCCESS: return 0;
  case ERROR_FILE_NOT_FOUND: case ERROR_PATH_NOT_FOUND: case ERROR_INVALID_DRIVE:
  case ERROR_BAD_PATHNAME: case ERROR_BAD_NETPATH: case ERROR_BAD_NET_NAME:
  case ERROR_NO_MORE_FILES: case ERROR_INVALID_NAME: case ERROR_ENVVAR_NOT_FOUND:
  case ERROR_MOD_NOT_FOUND: case ERROR_PROC_NOT_FOUND: return ENOENT;
  case ERROR_ACCESS_DENIED: case ERROR_CURRENT_DIRECTORY: case ERROR_NETWORK_ACCESS_DENIED:
  case ERROR_CANNOT_MAKE: case ERROR_ELEVATION_REQUIRED: return EACCES;
  case ERROR_PRIVILEGE_NOT_HELD: return EPERM;
  case ERROR_WRITE_PROTECT: return EROFS;
  // Another program has it open without sharing it.
  case ERROR_SHARING_VIOLATION: case ERROR_LOCK_VIOLATION: case ERROR_USER_MAPPED_FILE:
  case ERROR_BUSY: case ERROR_DELETE_PENDING: return EBUSY;
  case ERROR_FILE_EXISTS: case ERROR_ALREADY_EXISTS: return EEXIST;
  case ERROR_DIRECTORY: return ENOTDIR;
  case ERROR_DIR_NOT_EMPTY: return ENOTEMPTY;
  case ERROR_NOT_SAME_DEVICE: return EXDEV;
  case ERROR_DISK_FULL: case ERROR_HANDLE_DISK_FULL: return ENOSPC;
  case ERROR_TOO_MANY_OPEN_FILES: return EMFILE;
  case ERROR_NOT_ENOUGH_MEMORY: case ERROR_OUTOFMEMORY: return ENOMEM;
  case ERROR_FILENAME_EXCED_RANGE: return ENAMETOOLONG;
  case ERROR_CANT_RESOLVE_FILENAME: return ELOOP;
  case ERROR_TOO_MANY_LINKS: return EMLINK;
  case ERROR_INVALID_HANDLE: return EBADF;
  case ERROR_BROKEN_PIPE: case ERROR_NO_DATA: return EPIPE;
  case ERROR_NOT_SUPPORTED: case ERROR_CALL_NOT_IMPLEMENTED: case ERROR_INVALID_FUNCTION:
    return ENOSYS;
  case ERROR_OPERATION_ABORTED: return EINTR;
  case ERROR_NOT_READY: case ERROR_IO_DEVICE: case ERROR_CRC: return EIO;
  default: return EINVAL;
  }
}

// Sets `errno` from the last Win32 error: -1, for a failed call's result.
static int win_fail(void) {
  errno = win_errno(GetLastError());
  return -1;
}

// UTF-16 text of any length as NUL-terminated UTF-8, from malloc; NULL if
// memory ran out. An unpaired surrogate becomes U+FFFD.
//
static char *win_utf8_n(const wchar_t *w, size_t len) {
  int n = len ? WideCharToMultiByte(CP_UTF8, 0, w, (int)len, 0, 0, 0, 0) : 0;
  char *p = malloc((size_t)n + 1);
  if (!p) return 0;
  if (n) WideCharToMultiByte(CP_UTF8, 0, w, (int)len, p, n, 0, 0);
  p[n] = 0;
  return p;
}
static char *win_utf8(const wchar_t *w) { return win_utf8_n(w, wcslen(w)); }

// UTF-8 text as NUL-terminated UTF-16, from malloc; NULL if memory ran out.
static wchar_t *win_wide(const char *s) {
  int n = MultiByteToWideChar(CP_UTF8, 0, s, -1, 0, 0);
  wchar_t *w = n > 0 ? malloc((size_t)n * sizeof *w) : 0;
  if (w) MultiByteToWideChar(CP_UTF8, 0, s, -1, w, n);
  return w;
}

// A path for a wide Win32 call, from malloc; NULL with `errno` set if it
// can't be one. Windows refuses paths of 260 characters and more (248 for a
// folder) unless they're absolute and start with `\\?\`, which also turns
// off `/`, `.` and `..`, so only a long one is made into that.
static wchar_t *win_path(const char *s) {
  // As POSIX: an empty path is no file's.
  if (!*s) return errno = ENOENT, (wchar_t *)0;
  wchar_t *w = win_wide(s);
  if (!w) return errno = ENOMEM, (wchar_t *)0;
  // `/` is `\` to Windows, but Wine takes a path that starts with one `/`
  // as Linux's, not from the drive's root.
  if (w[0] == '/') w[0] = '\\';
  if (wcslen(w) < 240 || !wcsncmp(w, L"\\\\?\\", 4) || !wcsncmp(w, L"\\\\.\\", 4)) return w;
  DWORD n = GetFullPathNameW(w, 0, 0, 0);
  wchar_t *full = n ? malloc((n + 8) * sizeof *full) : 0;
  if (!full) {
    free(w);
    return errno = ENOMEM, (wchar_t *)0;
  }
  // Room for `\\?\UNC\` before it, whose last `\` stands for the first two
  // of `\\server\share`.
  wchar_t *at = full + 8;
  DWORD k = GetFullPathNameW(w, n, at, 0);
  free(w);
  if (!k || k >= n) {
    free(full);
    return errno = EINVAL, (wchar_t *)0;
  }
  if (!wcsncmp(at, L"\\\\?\\", 4) || !wcsncmp(at, L"\\\\.\\", 4)) {
    memmove(full, at, (k + 1) * sizeof *full);
  } else if (at[0] == '\\' && at[1] == '\\') {
    memmove(full + 8, at + 2, (k - 1) * sizeof *full);
    memcpy(full, L"\\\\?\\UNC\\", 8 * sizeof *full);
  } else {
    memmove(full + 4, at, (k + 1) * sizeof *full);
    memcpy(full, L"\\\\?\\", 4 * sizeof *full);
  }
  return full;
}

// Every handle shares its file for reading, writing and deleting, so one
// can be renamed or deleted while it's open, as on POSIX.
#define WIN_SHARE (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
#define WIN_READ_ONLY(mode) (!((mode) & 0200))

#define O_CLOEXEC _O_NOINHERIT

// `stat`'s answer, in the names the rest of this file uses.
#define S_IFLNK 0120000
#define S_IFSOCK 0140000
typedef struct WinStat {
  int64_t st_size, st_mtime, st_mtime_ns;
  uint64_t st_dev, st_ino;
  unsigned st_mode;
} WinStat;

// Whether a file is a symlink or a junction. Other reparse points (a file
// kept in OneDrive, an app's alias) are read through and look like files.
static int win_is_link(HANDLE h, DWORD attributes) {
  FILE_ATTRIBUTE_TAG_INFO tag;
  return (attributes & FILE_ATTRIBUTE_REPARSE_POINT) &&
         GetFileInformationByHandleEx(h, FileAttributeTagInfo, &tag, sizeof tag) &&
         (tag.ReparseTag == IO_REPARSE_TAG_SYMLINK ||
          tag.ReparseTag == IO_REPARSE_TAG_MOUNT_POINT);
}

// Windows runs a file for its extension, not a permission.
static int win_runs(const wchar_t *path) {
  const wchar_t *dot = wcsrchr(path, '.');
  return dot && (!_wcsicmp(dot, L".exe") || !_wcsicmp(dot, L".com") || !_wcsicmp(dot, L".bat") ||
                 !_wcsicmp(dot, L".cmd"));
}

// What `stat` says about an open file, or `lstat` with `link`: 0, or -1.
static int win_stat_handle(HANDLE h, WinStat *st, int link, int runs) {
  memset(st, 0, sizeof *st);
  DWORD type = GetFileType(h);
  if (type != FILE_TYPE_DISK) {
    st->st_mode = (type == FILE_TYPE_PIPE ? S_IFIFO : S_IFCHR) | 0666;
    return 0;
  }
  BY_HANDLE_FILE_INFORMATION i;
  if (!GetFileInformationByHandle(h, &i)) return win_fail();
  DWORD at = i.dwFileAttributes;
  int perm = at & FILE_ATTRIBUTE_READONLY ? 0444 : 0666;
  if (link && win_is_link(h, at)) st->st_mode = S_IFLNK | 0777;
  else if (at & FILE_ATTRIBUTE_DIRECTORY) st->st_mode = S_IFDIR | 0777;
  else st->st_mode = S_IFREG | perm | (runs ? 0111 : 0);
  st->st_size = (int64_t)((uint64_t)i.nFileSizeHigh << 32 | i.nFileSizeLow);
  st->st_dev = i.dwVolumeSerialNumber;
  st->st_ino = (uint64_t)i.nFileIndexHigh << 32 | i.nFileIndexLow;
  // 100 ns steps from 1601.
  int64_t t = (int64_t)((uint64_t)i.ftLastWriteTime.dwHighDateTime << 32 |
                        i.ftLastWriteTime.dwLowDateTime) - 116444736000000000LL;
  st->st_mtime = t / 10000000;
  int64_t rem = t % 10000000;
  if (rem < 0) rem += 10000000, st->st_mtime -= 1;
  st->st_mtime_ns = rem * 100;
  return 0;
}

// Whether a file could be run goes by its name, which isn't known here.
static int win_fstat(int fd, WinStat *st) {
  HANDLE h = (HANDLE)_get_osfhandle(fd);
  if (h == INVALID_HANDLE_VALUE) return errno = EBADF, -1;
  return win_stat_handle(h, st, 0, 0);
}

static int win_stat(const char *path, WinStat *st, int follow) {
  wchar_t *w = win_path(path);
  if (!w) return -1;
  HANDLE h = CreateFileW(w, FILE_READ_ATTRIBUTES, WIN_SHARE, 0, OPEN_EXISTING,
                         FILE_FLAG_BACKUP_SEMANTICS | (follow ? 0 : FILE_FLAG_OPEN_REPARSE_POINT),
                         0);
  int runs = win_runs(w);
  free(w);
  if (h == INVALID_HANDLE_VALUE) return win_fail();
  int r = win_stat_handle(h, st, !follow, runs);
  int e = errno;
  CloseHandle(h);
  errno = e;
  return r;
}

static int win_is_dir(const wchar_t *w) {
  DWORD at = GetFileAttributesW(w);
  return at != INVALID_FILE_ATTRIBUTES && (at & FILE_ATTRIBUTE_DIRECTORY);
}

// Descriptors opened to append only, by number (the C runtime has at most
// 8192): readable for Windows, since locking needs that, and not for Rain.
static unsigned char win_append_only[8192];

static int win_open(const char *path, int flags, unsigned mode) {
  wchar_t *w = win_path(path);
  if (!w) return -1;
  int how = flags & (_O_WRONLY | _O_RDWR);
  DWORD access = how == _O_WRONLY ? GENERIC_WRITE : how ? GENERIC_READ | GENERIC_WRITE : GENERIC_READ;
  // Without FILE_WRITE_DATA, Windows puts every write at the end itself,
  // other programs' writes in between or not.
  if (flags & _O_APPEND)
    access = GENERIC_READ | FILE_APPEND_DATA | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE;
  int append_only = (flags & _O_APPEND) && how == _O_WRONLY;
  DWORD make = !(flags & _O_CREAT) ? OPEN_EXISTING : flags & _O_EXCL ? CREATE_NEW : OPEN_ALWAYS;
  DWORD attributes = (flags & _O_CREAT) && WIN_READ_ONLY(mode) ? FILE_ATTRIBUTE_READONLY
                                                               : FILE_ATTRIBUTE_NORMAL;
  HANDLE h = CreateFileW(w, access, WIN_SHARE, 0, make, attributes, 0);
  // A file that may be written and not read can be appended to, not locked.
  if (h == INVALID_HANDLE_VALUE && append_only && GetLastError() == ERROR_ACCESS_DENIED)
    h = CreateFileW(w, access & ~GENERIC_READ, WIN_SHARE, 0, make, attributes, 0);
  if (h == INVALID_HANDLE_VALUE) {
    win_fail();
    if (errno == EACCES && win_is_dir(w)) errno = EISDIR;
    free(w);
    return -1;
  }
  free(w);
  // Emptied after it's open rather than with CREATE_ALWAYS, which refuses
  // hidden files and drops a file's attributes.
  if ((flags & _O_TRUNC) && GetFileType(h) == FILE_TYPE_DISK) {
    FILE_END_OF_FILE_INFO end = {0};
    if (!SetFileInformationByHandle(h, FileEndOfFileInfo, &end, sizeof end)) {
      win_fail();
      CloseHandle(h);
      return -1;
    }
  }
  int fd = _open_osfhandle((intptr_t)h, _O_NOINHERIT | _O_BINARY);
  if (fd < 0) CloseHandle(h);
  else if (fd < (int)sizeof win_append_only) win_append_only[fd] = (unsigned char)append_only;
  return fd;
}

// The handle of a descriptor, or INVALID_HANDLE_VALUE with `errno` EBADF.
static HANDLE win_handle(int fd) {
  HANDLE h = fd < 0 ? INVALID_HANDLE_VALUE : (HANDLE)_get_osfhandle(fd);
  // -2: a standard stream the program started without.
  if (h == INVALID_HANDLE_VALUE || h == (HANDLE)-2) return errno = EBADF, INVALID_HANDLE_VALUE;
  return h;
}

static int win_console(HANDLE h, DWORD *mode) { return GetConsoleMode(h, mode) != 0; }

// Text typed at a console, which only its own call gives as Unicode, as
// UTF-8. What didn't fit in the caller's buffer waits for the next read.
// Ctrl-Z at the start of a line ends the input, as in every console program.
static ssize_t win_console_read(HANDLE h, char *out, size_t n) {
  static char left[1024];
  static size_t left_at, left_len;
  static wchar_t half;  // the first half of a surrogate pair, whose second is still to come
  if (!n) return 0;
  while (left_at == left_len) {
    wchar_t w[257];
    DWORD k = 0, got = 0;
    if (half) w[k++] = half, half = 0;
    if (!ReadConsoleW(h, w + k, 256, &got, 0)) return win_fail();
    // Ctrl-C: nothing read, and the program is about to end.
    if (!got) return errno = EINTR, -1;
    if (!k && w[0] == 26) return 0;
    k += got;
    if (IS_HIGH_SURROGATE(w[k - 1])) half = w[--k];
    if (k) left_len = (size_t)WideCharToMultiByte(CP_UTF8, 0, w, (int)k, left, sizeof left, 0, 0);
    left_at = 0;
  }
  if (n > left_len - left_at) n = left_len - left_at;
  memcpy(out, left + left_at, n);
  left_at += n;
  return (ssize_t)n;
}

static ssize_t win_read(int fd, void *out, size_t n) {
  HANDLE h = win_handle(fd);
  DWORD mode, got = 0;
  if (h == INVALID_HANDLE_VALUE) return -1;
  if (fd < (int)sizeof win_append_only && win_append_only[fd]) return errno = EBADF, -1;
  if (win_console(h, &mode)) return win_console_read(h, out, n);
  if (ReadFile(h, out, (DWORD)(n > 0x40000000 ? 0x40000000 : n), &got, 0)) return (ssize_t)got;
  DWORD e = GetLastError();
  // The end of a pipe.
  if (e == ERROR_BROKEN_PIPE || e == ERROR_HANDLE_EOF) return 0;
  // Not open for reading, which POSIX calls a bad descriptor.
  errno = e == ERROR_ACCESS_DENIED ? EBADF : win_errno(e);
  return -1;
}

// Writes text to a console through its own call, since the bytes would be
// read in the console's code page. `out`
// flushes anywhere, so the first bytes of a character wait here, by
// descriptor, for the rest of it.
static int win_console_write(HANDLE h, int fd, const char *s, size_t n) {
  static char part[2][4];
  static size_t part_len[2];
  size_t which = fd == 2, k = part_len[which];
  char *all = malloc(k + n);
  wchar_t *w = malloc((k + n) * sizeof *w);
  if (!all || !w) return free(all), free(w), errno = ENOMEM, -1;
  memcpy(all, part[which], k);
  memcpy(all + k, s, n);
  n += k;
  // A lead byte near the end, whose character needs more than there is.
  size_t keep = 0;
  for (size_t i = 1; i <= 3 && i <= n; i++) {
    unsigned char c = (unsigned char)all[n - i];
    if ((c & 0xc0) == 0x80) continue;
    if (c >= 0xc0 && i < (c >= 0xf0 ? 4u : c >= 0xe0 ? 3u : 2u)) keep = i;
    break;
  }
  memcpy(part[which], all + n - keep, keep);
  part_len[which] = keep;
  n -= keep;
  int ok = 1, len = 0;
  if (n) len = MultiByteToWideChar(CP_UTF8, 0, all, (int)n, w, (int)n);
  // Older consoles take at most 64 KiB at once.
  for (int at = 0; ok && at < len;) {
    DWORD done = 0, some = (DWORD)(len - at > 16000 ? 16000 : len - at);
    if (some > 1 && at + (int)some < len && IS_HIGH_SURROGATE(w[at + some - 1])) some--;
    ok = WriteConsoleW(h, w + at, some, &done, 0) && done;
    at += (int)done;
  }
  if (!ok) win_fail();
  free(all);
  free(w);
  return ok ? 0 : -1;
}

static ssize_t win_write(int fd, const void *s, size_t n) {
  HANDLE h = win_handle(fd);
  DWORD mode, done = 0;
  if (h == INVALID_HANDLE_VALUE) return -1;
  if (n > 0x4000000) n = 0x4000000;
  if (!n) return 0;
  if (win_console(h, &mode)) return win_console_write(h, fd, s, n) < 0 ? -1 : (ssize_t)n;
  if (WriteFile(h, s, (DWORD)n, &done, 0)) return (ssize_t)done;
  errno = GetLastError() == ERROR_ACCESS_DENIED ? EBADF : win_errno(GetLastError());
  return -1;
}

static int64_t win_seek(int fd, int64_t off, int whence) {
  HANDLE h = win_handle(fd);
  if (h == INVALID_HANDLE_VALUE) return -1;
  if (GetFileType(h) != FILE_TYPE_DISK) return errno = ESPIPE, -1;
  LARGE_INTEGER to = {.QuadPart = off}, at;
  return SetFilePointerEx(h, to, &at, (DWORD)whence) ? at.QuadPart : win_fail();
}

static int win_truncate(int fd, int64_t size) {
  HANDLE h = win_handle(fd);
  if (h == INVALID_HANDLE_VALUE) return -1;
  if (size < 0) return errno = EINVAL, -1;
  FILE_END_OF_FILE_INFO end = {.EndOfFile.QuadPart = size};
  if (SetFileInformationByHandle(h, FileEndOfFileInfo, &end, sizeof end)) return 0;
  // A file opened to append can't change what it has (see `win_open`):
  // asked again as a writer, unless it was only opened to read.
  DWORD e = GetLastError();
  if (e == ERROR_ACCESS_DENIED) {
    IO_STATUS_BLOCK io;
    FILE_ACCESS_INFORMATION had = {0};
    NtQueryInformationFile(h, &io, &had, sizeof had, FileAccessInformation);
    if (had.AccessFlags & FILE_APPEND_DATA) {
      HANDLE b = ReOpenFile(h, GENERIC_WRITE, WIN_SHARE, 0);
      if (b == INVALID_HANDLE_VALUE) return win_fail();
      BOOL ok = SetFileInformationByHandle(b, FileEndOfFileInfo, &end, sizeof end);
      int r = ok ? 0 : win_fail();
      CloseHandle(b);
      return r;
    }
    return errno = EINVAL, -1;  // as POSIX, for a file open to read
  }
  return errno = win_errno(e), -1;
}

static int win_sync(int fd) {
  HANDLE h = win_handle(fd);
  if (h == INVALID_HANDLE_VALUE) return -1;
  return FlushFileBuffers(h) ? 0 : win_fail();
}

// `flock`: 0, 1 when another lock is in the way, or -errno. A Windows lock
// keeps others from reading and writing what it covers, so this one covers
// a single byte no file reaches: other programs' locks on a whole file
// (Rust's and Go's `lock`) still meet it. `op`: 1 shared, 2 exclusive, 3 none.
static int64_t win_flock(int fd, int64_t op) {
  HANDLE h = win_handle(fd);
  if (h == INVALID_HANDLE_VALUE) return -EBADF;
  OVERLAPPED at = {.Offset = 0xfffffffe, .OffsetHigh = 0x7fffffff};
  // The one held is let go first: `flock` changes a lock, and Windows
  // would add a second one, or wait for its own.
  UnlockFileEx(h, 0, 1, 0, &at);
  if (op != 1 && op != 2) return 0;
  DWORD how = LOCKFILE_FAIL_IMMEDIATELY | (op == 2 ? LOCKFILE_EXCLUSIVE_LOCK : 0);
  if (LockFileEx(h, how, 0, 1, 0, &at)) return 0;
  DWORD e = GetLastError();
  return e == ERROR_LOCK_VIOLATION || e == ERROR_IO_PENDING ? 1 : -(int64_t)win_errno(e);
}

// Deletes the file or link `h` has open. Its name goes at once, as on
// POSIX, where Windows can do that (10 1809 on NTFS); elsewhere it goes
// once the last program closes it. A read-only file is deleted too.
static int win_delete_handle(HANDLE h) {
  FILE_DISPOSITION_INFO_EX ex = {FILE_DISPOSITION_FLAG_DELETE |
                                 FILE_DISPOSITION_FLAG_POSIX_SEMANTICS |
                                 FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE};
  if (SetFileInformationByHandle(h, FileDispositionInfoEx, &ex, sizeof ex)) return 0;
  DWORD e = GetLastError();
  if (e != ERROR_INVALID_PARAMETER && e != ERROR_NOT_SUPPORTED && e != ERROR_INVALID_FUNCTION &&
      e != ERROR_CALL_NOT_IMPLEMENTED && e != ERROR_ACCESS_DENIED)
    return win_fail();
  FILE_BASIC_INFO basic;
  if (GetFileInformationByHandleEx(h, FileBasicInfo, &basic, sizeof basic) &&
      (basic.FileAttributes & FILE_ATTRIBUTE_READONLY)) {
    basic.FileAttributes &= ~(DWORD)FILE_ATTRIBUTE_READONLY;
    if (!basic.FileAttributes) basic.FileAttributes = FILE_ATTRIBUTE_NORMAL;
    SetFileInformationByHandle(h, FileBasicInfo, &basic, sizeof basic);
  }
  FILE_DISPOSITION_INFO one = {TRUE};
  return SetFileInformationByHandle(h, FileDispositionInfo, &one, sizeof one) ? 0 : win_fail();
}

// Opens what a path names (a link itself) to delete it. Some files and
// file systems allow DELETE and not the change of attributes a read-only
// file may need.
static HANDLE win_open_delete(const wchar_t *w) {
  DWORD flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
  HANDLE h = CreateFileW(w, DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES, WIN_SHARE, 0,
                         OPEN_EXISTING, flags, 0);
  if (h == INVALID_HANDLE_VALUE && GetLastError() == ERROR_ACCESS_DENIED)
    h = CreateFileW(w, DELETE | FILE_READ_ATTRIBUTES, WIN_SHARE, 0, OPEN_EXISTING, flags, 0);
  return h;
}

// `unlink` (a file or a link, to a folder too), or `rmdir` (an empty folder).
static int win_remove(const char *path, int folder) {
  wchar_t *w = win_path(path);
  if (!w) return -1;
  HANDLE h = win_open_delete(w);
  free(w);
  if (h == INVALID_HANDLE_VALUE) return win_fail();
  FILE_ATTRIBUTE_TAG_INFO at = {0};
  GetFileInformationByHandleEx(h, FileAttributeTagInfo, &at, sizeof at);
  int is_folder = (at.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) && !win_is_link(h, at.FileAttributes);
  int r;
  if (folder && !is_folder) r = (errno = ENOTDIR, -1);
  else if (!folder && is_folder) r = (errno = EISDIR, -1);
  else r = win_delete_handle(h);
  int e = errno;
  CloseHandle(h);
  errno = e;
  return r;
}

static int win_mkdir(const char *path) {
  wchar_t *w = win_path(path);
  if (!w) return -1;
  int r = CreateDirectoryW(w, 0) ? 0 : win_fail();
  free(w);
  return r;
}

// The one permission a Windows file has is being read-only; a folder
// hasn't even that.
static int win_chmod_handle(HANDLE h, unsigned mode) {
  FILE_BASIC_INFO b;
  int r = GetFileInformationByHandleEx(h, FileBasicInfo, &b, sizeof b) ? 0 : win_fail();
  if (r == 0 && !(b.FileAttributes & FILE_ATTRIBUTE_DIRECTORY)) {
    DWORD at = b.FileAttributes & ~(DWORD)(FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_NORMAL);
    if (WIN_READ_ONLY(mode)) at |= FILE_ATTRIBUTE_READONLY;
    b.FileAttributes = at ? at : FILE_ATTRIBUTE_NORMAL;
    if (!SetFileInformationByHandle(h, FileBasicInfo, &b, sizeof b)) r = win_fail();
  }
  return r;
}

static int win_fchmod(int fd, unsigned mode) {
  HANDLE h = (HANDLE)_get_osfhandle(fd);
  if (h == INVALID_HANDLE_VALUE) return errno = EBADF, -1;
  return win_chmod_handle(h, mode);
}

static int win_chmod(const char *path, unsigned mode) {
  wchar_t *w = win_path(path);
  if (!w) return -1;
  HANDLE h = CreateFileW(w, FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES, WIN_SHARE, 0,
                         OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, 0);
  if (h == INVALID_HANDLE_VALUE) {
    int r = win_fail();
    // Wine doesn't open a read-only file for this, but changes it by path
    // (which on Windows would change a symlink, not its target).
    DWORD at = errno == EACCES && !WIN_READ_ONLY(mode) ? GetFileAttributesW(w) : INVALID_FILE_ATTRIBUTES;
    if (at != INVALID_FILE_ATTRIBUTES && !(at & FILE_ATTRIBUTE_REPARSE_POINT) &&
        SetFileAttributesW(w, (at & ~(DWORD)FILE_ATTRIBUTE_READONLY) | FILE_ATTRIBUTE_NORMAL))
      r = 0;
    free(w);
    return r;
  }
  free(w);
  int r = win_chmod_handle(h, mode);
  CloseHandle(h);
  return r;
}

// Takes the place of a file at `to`, one that's open too where Windows can
// (10 1809 on NTFS).
static int win_rename(const char *from, const char *to) {
  wchar_t *a = win_path(from), *b = a ? win_path(to) : 0;
  if (!b) return free(a), -1;
  int r = MoveFileExW(a, b, MOVEFILE_REPLACE_EXISTING) ? 0 : win_fail();
  // The plain call refuses while the file it replaces is open, so asked
  // again by handle.
  if (r < 0 && (errno == EACCES || errno == EBUSY) && !win_is_dir(b)) {
    DWORD n = GetFullPathNameW(b, 0, 0, 0);
    FILE_RENAME_INFO *i = calloc(1, sizeof *i + n * sizeof(wchar_t));
    HANDLE h = i && n ? win_open_delete(a) : INVALID_HANDLE_VALUE;
    if (h != INVALID_HANDLE_VALUE) {
      i->Flags = FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS;
      i->FileNameLength = GetFullPathNameW(b, n, i->FileName, 0) * (DWORD)sizeof(wchar_t);
      if (SetFileInformationByHandle(h, FileRenameInfoEx, i,
                                     (DWORD)(sizeof *i + n * sizeof(wchar_t))))
        r = 0;
      CloseHandle(h);
    }
    free(i);
  }
  free(a);
  free(b);
  return r;
}

// A symlink, which needs Windows' developer mode or an administrator
// (EPERM otherwise). Windows has two kinds, for files and for folders: it's
// a folder's if the target is one now. The target is kept with `\`, since
// Windows doesn't follow a relative one with `/`.
static int win_symlink(const char *target, const char *link) {
  wchar_t *l = win_path(link), *t = l ? win_wide(target) : 0;
  if (!t) return free(l), -1;
  for (wchar_t *p = t; *p; p++)
    if (*p == '/') *p = '\\';
  // A relative target starts from the link's folder.
  int relative = t[0] != '\\' && !(t[0] && t[1] == ':');
  size_t n = 0;
  if (relative)
    for (size_t i = 0; l[i]; i++)
      if (l[i] == '\\' || l[i] == '/') n = i + 1;
  wchar_t *at = malloc((n + wcslen(t) + 1) * sizeof *at);
  if (!at) out_of_memory();
  memcpy(at, l, n * sizeof *at);
  wcscpy(at + n, t);
  DWORD kind = win_is_dir(at) ? SYMBOLIC_LINK_FLAG_DIRECTORY : 0;
  free(at);
  int ok = CreateSymbolicLinkW(l, t, kind | SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE);
  // Before Windows 10 1703 that flag was an error.
  if (!ok && GetLastError() == ERROR_INVALID_PARAMETER) ok = CreateSymbolicLinkW(l, t, kind);
  int r = ok ? 0 : win_fail();
  // Wine 10 says it made one and doesn't.
  if (ok && GetFileAttributesW(l) == INVALID_FILE_ATTRIBUTES) r = (errno = ENOSYS, -1);
  free(l);
  free(t);
  return r;
}

static int win_link(const char *target, const char *link) {
  wchar_t *t = win_path(target), *l = t ? win_path(link) : 0;
  if (!l) return free(t), -1;
  int r = CreateHardLinkW(l, t, 0) ? 0 : win_fail();
  free(t);
  free(l);
  return r;
}

static FILETIME win_filetime(int64_t ns) {
  // Down to 100 ns, before 1970 too.
  int64_t t = ns / 100 - (ns % 100 < 0) + 116444736000000000LL;
  FILETIME f = {(DWORD)t, (DWORD)((uint64_t)t >> 32)};
  return f;
}

static int win_set_times(const char *path, int64_t atime, int64_t mtime, int follow) {
  wchar_t *w = win_path(path);
  if (!w) return -1;
  HANDLE h = CreateFileW(w, FILE_WRITE_ATTRIBUTES, WIN_SHARE, 0, OPEN_EXISTING,
                         FILE_FLAG_BACKUP_SEMANTICS | (follow ? 0 : FILE_FLAG_OPEN_REPARSE_POINT),
                         0);
  free(w);
  if (h == INVALID_HANDLE_VALUE) return win_fail();
  FILETIME a = win_filetime(atime), m = win_filetime(mtime);
  int r = SetFileTime(h, 0, &a, &m) ? 0 : win_fail();
  CloseHandle(h);
  return r;
}

// Without the `\\?\` Windows puts before a full path: `win_path` adds it
// again where it's needed.
static char *win_plain_path(wchar_t *w) {
  if (!wcsncmp(w, L"\\\\?\\UNC\\", 8)) {
    w += 6;
    w[0] = '\\';
  } else if (!wcsncmp(w, L"\\\\?\\", 4) && w[4] && w[5] == ':') {
    w += 4;
  }
  return win_utf8(w);
}

static char *win_real_path(const char *path) {
  wchar_t *w = win_path(path);
  if (!w) return 0;
  HANDLE h = CreateFileW(w, 0, WIN_SHARE, 0, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, 0);
  free(w);
  if (h == INVALID_HANDLE_VALUE) return win_fail(), (char *)0;
  static const DWORD max = 32768;
  wchar_t *full = malloc(max * sizeof *full);
  if (!full) out_of_memory();
  DWORD n = GetFinalPathNameByHandleW(h, full, max, FILE_NAME_NORMALIZED | VOLUME_NAME_DOS);
  char *r = 0;
  if (n && n < max) r = win_plain_path(full);
  else win_fail();
  CloseHandle(h);
  free(full);
  return r;
}

// What FSCTL_GET_REPARSE_POINT gives (only the driver kit declares it).
typedef struct WinReparse {
  ULONG tag;
  USHORT len, reserved;
  USHORT to_at, to_len, shown_at, shown_len;  // in bytes, into `text`
  WCHAR text[1];  // a symlink's starts with a ULONG of flags
} WinReparse;

static char *win_read_link(const char *path) {
  wchar_t *w = win_path(path);
  if (!w) return 0;
  HANDLE h = CreateFileW(w, FILE_READ_ATTRIBUTES, WIN_SHARE, 0, OPEN_EXISTING,
                         FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, 0);
  free(w);
  if (h == INVALID_HANDLE_VALUE) return win_fail(), (char *)0;
  union {
    WinReparse r;
    char bytes[MAXIMUM_REPARSE_DATA_BUFFER_SIZE];
  } *b = malloc(sizeof *b);
  if (!b) out_of_memory();
  DWORD got = 0;
  BOOL ok = DeviceIoControl(h, FSCTL_GET_REPARSE_POINT, 0, 0, b, sizeof *b, &got, 0);
  CloseHandle(h);
  char *out = 0;
  if (ok && got > offsetof(WinReparse, text) &&
      (b->r.tag == IO_REPARSE_TAG_SYMLINK || b->r.tag == IO_REPARSE_TAG_MOUNT_POINT)) {
    size_t text = offsetof(WinReparse, text) + (b->r.tag == IO_REPARSE_TAG_SYMLINK ? 4 : 0);
    // What it was made with, or if it doesn't say, where it leads.
    int shown = b->r.shown_len > 0;
    size_t at = text + (shown ? b->r.shown_at : b->r.to_at);
    size_t n = shown ? b->r.shown_len : b->r.to_len;
    if (at + n <= got) {
      wchar_t *t = (wchar_t *)(b->bytes + at);
      n /= sizeof *t;
      if (n > 4 && !wcsncmp(t, L"\\??\\", 4)) t += 4, n -= 4;
      out = win_utf8_n(t, n);
    }
  }
  free(b);
  if (!out) errno = EINVAL;  // not a link
  return out;
}

static int win_access(const char *path, int64_t mode) {
  WinStat st;
  if (win_stat(path, &st, 1) < 0) return 0;
  if ((st.st_mode & S_IFMT) == S_IFDIR) return 1;
  return mode == 2 ? (st.st_mode & 0200) != 0 : mode == 4 ? (st.st_mode & 0100) != 0 : 1;
}

static char *win_cwd(void) {
  DWORD n = GetCurrentDirectoryW(0, 0);
  wchar_t *w = n ? malloc(n * sizeof *w) : 0;
  char *p = w && GetCurrentDirectoryW(n, w) < n ? win_plain_path(w) : 0;
  if (!p) win_fail();
  free(w);
  return p;
}

static int win_chdir(const char *path) {
  wchar_t *w = win_path(path);
  if (!w) return -1;
  int r = SetCurrentDirectoryW(w) ? 0 : win_fail();
  free(w);
  return r;
}

// Runs `each` with every entry of the open folder `dir` but `.` and `..`,
// until one gives nonzero: that, or -1 with `errno`.
static int win_each_entry(HANDLE dir, int (*each)(void *, const wchar_t *, size_t), void *to) {
  // Entries hold 64-bit numbers.
  int64_t buf[8192];
  int r = 0;
  FILE_INFO_BY_HANDLE_CLASS how = FileFullDirectoryRestartInfo;
  while (GetFileInformationByHandleEx(dir, how, buf, sizeof buf)) {
    how = FileFullDirectoryInfo;
    for (char *at = (char *)buf;;) {
      FILE_FULL_DIR_INFO *e = (FILE_FULL_DIR_INFO *)at;
      size_t n = e->FileNameLength / sizeof(wchar_t);
      int dots = e->FileName[0] == '.' && (n == 1 || (n == 2 && e->FileName[1] == '.'));
      if (!dots && (r = each(to, e->FileName, n)) != 0) return r;
      if (!e->NextEntryOffset) break;
      at += e->NextEntryOffset;
    }
  }
  // ERROR_FILE_NOT_FOUND: a drive's empty root.
  DWORD e = GetLastError();
  return e == ERROR_NO_MORE_FILES || e == ERROR_FILE_NOT_FOUND ? 0 : win_fail();
}

static HANDLE win_open_dir(const char *path) {
  wchar_t *w = win_path(path);
  if (!w) return INVALID_HANDLE_VALUE;
  HANDLE h = CreateFileW(w, FILE_LIST_DIRECTORY | SYNCHRONIZE, WIN_SHARE, 0, OPEN_EXISTING,
                         FILE_FLAG_BACKUP_SEMANTICS, 0);
  if (h == INVALID_HANDLE_VALUE) win_fail();
  else if (!win_is_dir(w)) CloseHandle(h), h = INVALID_HANDLE_VALUE, errno = ENOTDIR;
  free(w);
  return h;
}

static int win_remove_entry(void *parent, const wchar_t *name, size_t n);

// Deletes what `h` has open, everything in it first if it's a folder.
static int win_remove_open(HANDLE h, int can_list) {
  FILE_ATTRIBUTE_TAG_INFO at = {0};
  if (!GetFileInformationByHandleEx(h, FileAttributeTagInfo, &at, sizeof at)) return win_fail();
  if ((at.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) &&
      !(at.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT)) {
    if (!can_list) return errno = EACCES, -1;
    // Again when something came in meanwhile, or a pass missed entries.
    for (int pass = 0; pass < 64; pass++) {
      if (win_each_entry(h, win_remove_entry, h) < 0) return -1;
      if (win_delete_handle(h) == 0) return 0;
      if (errno != ENOTEMPTY) return -1;
    }
    return -1;
  }
  return win_delete_handle(h);
}

// Deletes an entry of the open folder `parent` by its name there, not by a
// path, and without following it: a link swapped in for a folder while the
// tree goes is deleted itself (as `remove_tree_at` on other systems).
static int win_remove_entry(void *parent, const wchar_t *name, size_t n) {
  UNICODE_STRING u = {(USHORT)(n * 2), (USHORT)(n * 2), (wchar_t *)name};
  OBJECT_ATTRIBUTES what;
  InitializeObjectAttributes(&what, &u, 0, parent, 0);
  IO_STATUS_BLOCK io;
  HANDLE h;
  ULONG how = FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_FOR_BACKUP_INTENT;
  ACCESS_MASK access = DELETE | SYNCHRONIZE | FILE_READ_ATTRIBUTES;
  int can_list = 1;
  NTSTATUS st = NtOpenFile(&h, access | FILE_LIST_DIRECTORY | FILE_WRITE_ATTRIBUTES, &what, &io,
                           WIN_SHARE, how);
  // A file that may be deleted and not read.
  if (st < 0 && RtlNtStatusToDosError(st) == ERROR_ACCESS_DENIED)
    can_list = 0, st = NtOpenFile(&h, access, &what, &io, WIN_SHARE, how);
  if (st < 0) {
    DWORD e = RtlNtStatusToDosError(st);
    if (e == ERROR_FILE_NOT_FOUND || e == ERROR_DELETE_PENDING) return 0;  // gone already
    return errno = win_errno(e), -1;
  }
  int r = win_remove_open(h, can_list), e = errno;
  CloseHandle(h);
  errno = e;
  return r;
}

static int win_remove_tree(const char *path) {
  wchar_t *w = win_path(path);
  if (!w) return -1;
  DWORD flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
  int can_list = 1;
  HANDLE h = CreateFileW(w,
                         DELETE | SYNCHRONIZE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES |
                             FILE_LIST_DIRECTORY,
                         WIN_SHARE, 0, OPEN_EXISTING, flags, 0);
  if (h == INVALID_HANDLE_VALUE && GetLastError() == ERROR_ACCESS_DENIED)
    can_list = 0, h = win_open_delete(w);
  free(w);
  if (h == INVALID_HANDLE_VALUE) return win_fail();
  int r = win_remove_open(h, can_list), e = errno;
  CloseHandle(h);
  errno = e;
  return r;
}

// An environment variable, from malloc, or NULL; its name's case doesn't
// matter. Read from Windows, not with `getenv`, whose copy is in the
// system's code page.
static char *win_getenv(const char *name) {
  wchar_t *k = win_wide(name);
  if (!k) out_of_memory();
  char *out = 0;
  for (DWORD n = 256;;) {
    wchar_t *v = malloc(n * sizeof *v);
    if (!v) out_of_memory();
    SetLastError(0);
    DWORD got = GetEnvironmentVariableW(k, v, n);
    if (got < n) {
      if (got || GetLastError() != ERROR_ENVVAR_NOT_FOUND) out = win_utf8_n(v, got);
      free(v);
      break;
    }
    free(v);
    n = got;  // what it needs
  }
  free(k);
  return out;
}

// Sets a variable, or removes it when `value` is NULL. The C runtime keeps
// a copy, which C libraries' `getenv` reads, and there an empty value
// removes, so Windows is told as well.
static void win_setenv(const char *name, const char *value) {
  wchar_t *k = win_wide(name), *v = value ? win_wide(value) : 0;
  if (!k || (value && !v)) out_of_memory();
  _wputenv_s(k, v ? v : L"");
  SetEnvironmentVariableW(k, v);
  free(k);
  free(v);
}

// Up to 256 random bytes, as POSIX's: 0, or -1.
static int getentropy(void *p, size_t n) {
  return BCryptGenRandom(0, p, (ULONG)n, BCRYPT_USE_SYSTEM_PREFERRED_RNG) == 0 ? 0 : -1;
}

// `Math.lgamma` calls this, as Windows' `lgamma` doesn't give Gamma's sign:
// negative at -0.0 and between -1 and 0, -3 and -2, and so on.
double lgamma_r(double x, int *sign) {
  *sign = signbit(x) && (x == 0 || (x != floor(x) && fmod(floor(x), 2) != 0)) ? -1 : 1;
  return lgamma(x);
}
float lgammaf_r(float x, int *sign) {
  lgamma_r(x, sign);
  return lgammaf(x);
}

// Nanoseconds since 1970.
static int64_t win_clock_real(void) {
  FILETIME f;
  GetSystemTimePreciseAsFileTime(&f);
  int64_t t = (int64_t)((uint64_t)f.dwHighDateTime << 32 | f.dwLowDateTime);
  return (t - 116444736000000000LL) * 100;  // from 1601, in 100 ns
}
#endif

#define RAIN_MAX_DEPTH 10000
// A fiber's call stack has this many frames' room past the limit, for a
// `finalize` that starts near it: one that unwinding calls because the limit
// was reached has to run, or a panic that should end a fiber would end the
// program. Generated code hands it out (`MAX_DEPTH` and `CLEANUP_FRAMES` in
// crates/codegen_llvm).
#define RAIN_CLEANUP_FRAMES 256
#define RAIN_STACK_FRAMES (RAIN_MAX_DEPTH + 1 + RAIN_CLEANUP_FRAMES)
#define RAIN_PANIC_EXIT 101

// A panic unwinds its fiber (SPEC §7),
// except on WASM, which has no unwinding, and in builds with
// `panic: abort` (rain.yml), whose runtime is compiled with
// `-DRAIN_PANIC_ABORT` and ends the process at any panic, as before.
#if !RAIN_ONE_THREAD && !defined(RAIN_PANIC_ABORT)
#define RAIN_UNWIND 1
#else
#define RAIN_UNWIND 0
#endif

// ----- the monotonic clock -----

#if RAIN_TEST_WORLD
// A sleep moves a test's clock (see "the world a test sees").
static void test_world_sleep(int64_t ns);
#endif

// Nanoseconds from an arbitrary start, never going back: `Os.clock_mono`
// and the scheduler's timers and socket deadlines. On macOS that's
// `mach_continuous_time` (which counts while the machine sleeps, as
// CLOCK_MONOTONIC does there) scaled by the timebase: about 27
// instructions, against 196 for clock_gettime, which matters because
// `Http::Server` reads it for each request's deadlines (2026-11-02).
#if defined(__APPLE__)
#include <mach/mach_time.h>
static uint32_t mono_numer, mono_denom;  // 0 until first read

static int64_t mono_ns(void) {
  uint32_t d = __atomic_load_n(&mono_denom, __ATOMIC_ACQUIRE), n;
  if (d) {
    n = __atomic_load_n(&mono_numer, __ATOMIC_RELAXED);
  } else {
    mach_timebase_info_data_t tb;
    mach_timebase_info(&tb);
    n = tb.numer;
    d = tb.denom;
    __atomic_store_n(&mono_numer, n, __ATOMIC_RELAXED);
    __atomic_store_n(&mono_denom, d, __ATOMIC_RELEASE);
  }
  uint64_t t = mach_continuous_time();
  if (n == d) return (int64_t)t;
  return (int64_t)(t / d * n + t % d * n / d);
}
#elif RAIN_WINDOWS
static int64_t mono_ns(void) {
  LARGE_INTEGER f, t;
  QueryPerformanceFrequency(&f);
  QueryPerformanceCounter(&t);
  return t.QuadPart / f.QuadPart * 1000000000 + t.QuadPart % f.QuadPart * 1000000000 / f.QuadPart;
}
#else
static int64_t mono_ns(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return (int64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}
#endif

// ----- allocator interface -----

// Every heap allocation goes through `rain_allocator`. The default keeps
// free lists of small blocks by size class (every free passes the block's
// size, so blocks need no header) and uses malloc for the rest; arenas and
// custom allocators (M8) replace it. Under AddressSanitizer everything goes
// to malloc, so ASan sees each block. Each thread has its own lists; a block
// freed on another thread than the one that made it joins that thread's.
typedef struct RainAllocator {
  void *(*alloc)(void *ctx, size_t size);
  void (*free)(void *ctx, void *ptr, size_t size);
  void *ctx;
} RainAllocator;

#if defined(__SANITIZE_ADDRESS__)
#define RAIN_ASAN 1
#elif defined(__has_feature)
#if __has_feature(address_sanitizer)
#define RAIN_ASAN 1
#endif
#endif
#ifndef RAIN_ASAN
#define RAIN_ASAN 0
#endif
// ThreadSanitizer, for checking the runtime by hand: the runtime built with
// -fsanitize=thread and linked with a program's objects.
// Fibers tell it which stack runs.
#if defined(__SANITIZE_THREAD__)
#define RAIN_TSAN 1
#elif defined(__has_feature)
#if __has_feature(thread_sanitizer)
#define RAIN_TSAN 1
#endif
#endif
#ifndef RAIN_TSAN
#define RAIN_TSAN 0
#endif
// Dev builds and builds with a sanitizer check that a fiber never blocks
// while holding a `Lock`, and that `acquire` never re-enters (the driver
// sets it; release builds keep their cost).
#ifndef RAIN_CHECK_LOCKS
#define RAIN_CHECK_LOCKS 0
#endif
#if RAIN_TSAN
void *__tsan_get_current_fiber(void);
void *__tsan_create_fiber(unsigned flags);
void __tsan_destroy_fiber(void *fiber);
void __tsan_switch_to_fiber(void *fiber, unsigned flags);
#endif
#define RAIN_POOL (!RAIN_ASAN)

// Kept by the linker although nothing calls it: the sanitizer runtime
// looks these hooks up by name, and links drop what isn't reached.
#if defined(__ELF__)
#define RAIN_KEEP __attribute__((used, retain))
#else
#define RAIN_KEEP __attribute__((used))
#endif

#if RAIN_ASAN
// What macOS's own fork handlers allocate in a test server's children
// (`rain test --release --sanitize address`) isn't the program's leak, nor
// is the thread-local storage dyld makes for a system call's use on a
// worker thread (`getaddrinfo` sorting addresses on a parallel scope's
// thread), which lives as long as the thread, nor OpenSSL's per-thread
// state (a worker's error queue and random generators, freed when a thread
// ends, and workers run until the program does), nor what macOS's resolver
// sets up for the thread it first runs on, now a host-name lookup's helper
// (`dns_helper`): the Objective-C runtime's per-thread list of classes
// being initialized, and Foundation's thread object, thread-specific table
// and autorelease page, made when getaddrinfo loads libnetwork once.
const char *__lsan_default_suppressions(void);
RAIN_KEEP const char *__lsan_default_suppressions(void) {
  return "leak:_notify_fork_child\nleak:libSystem_atfork_child\nleak:instantiateVariable\n"
         "leak:_fetchInitializingClassList\nleak:_NSInitializePlatform\n"
         "leak:CRYPTO_THREAD_set_local_ex\nleak:ossl_err_get_state_int\n"
         "leak:rand_get0_public\nleak:rand_get0_private\n";
}
const char *__lsan_default_options(void);
RAIN_KEEP const char *__lsan_default_options(void) { return "print_suppressions=0"; }
#endif

// Size classes of 16 bytes up to POOL_MAX; blocks are carved from 64 KiB
// chunks and reused, never returned to the system.
#define POOL_MAX 512
#define POOL_CHUNK 65536
// A thread's allocation state, in one thread-local so the allocator's fast
// path looks it up once: the free lists, the running fiber's arena stack
// (saved and restored on every switch), and a count of allocations minus
// frees made on this thread, summed over threads for the leak check, and
// of every allocation made on it (`RAIN_ALLOC_STATS=1`).
struct RainArena;
typedef struct AllocState {
  void *pool_free[POOL_MAX / 16 + 1];
  char *pool_next, *pool_end;
  struct RainArena **stack;
  int *saved;
  int top;
  int level;  // where new memory comes from: 0 the heap, k the k-th arena
  int64_t live;
  int64_t total;
} AllocState;

#define ARENA_MAX 256
static struct RainArena *main_arenas[ARENA_MAX];
static int main_arena_saved[ARENA_MAX];
static _Thread_local AllocState alloc_state = {.stack = main_arenas, .saved = main_arena_saved};
#define arena_stack (alloc_state.stack)
#define arena_saved (alloc_state.saved)
#define arena_top (alloc_state.top)
#define alloc_level (alloc_state.level)

static inline void *pool_alloc(AllocState *A, size_t size) {
  if (!RAIN_POOL || size > POOL_MAX) return malloc(size);
  size_t c = (size + 15) / 16;
  void *p = A->pool_free[c];
  if (p) {
    A->pool_free[c] = *(void **)p;
    return p;
  }
  size_t bytes = c * 16;
  if ((size_t)(A->pool_end - A->pool_next) < bytes) {
    A->pool_next = malloc(POOL_CHUNK);
    if (!A->pool_next) return 0;
    A->pool_end = A->pool_next + POOL_CHUNK;
  }
  p = A->pool_next;
  A->pool_next += bytes;
  return p;
}

static inline void pool_free(AllocState *A, void *ptr, size_t size) {
  if (!RAIN_POOL || size > POOL_MAX) {
    free(ptr);
    return;
  }
  size_t c = (size + 15) / 16;
  *(void **)ptr = A->pool_free[c];
  A->pool_free[c] = ptr;
}

static void *default_alloc(void *ctx, size_t size) {
  (void)ctx;
  return pool_alloc(&alloc_state, size);
}

static void default_free(void *ctx, void *ptr, size_t size) {
  (void)ctx;
  pool_free(&alloc_state, ptr, size);
}

RainAllocator rain_allocator = {default_alloc, default_free, 0};

// Live allocations, for the leak check (`RAIN_CHECK_LEAKS=1`): each thread
// counts its own; threads register their counts to be summed at exit.
#define LIVE_ADD(n) (alloc_state.live += (n))
#define MAX_COUNTERS 80
static int64_t *live_counters[MAX_COUNTERS];
static int n_counters;
static pthread_mutex_t counters_lock = PTHREAD_MUTEX_INITIALIZER;

static void register_counter(void) {
  pthread_mutex_lock(&counters_lock);
  if (n_counters < MAX_COUNTERS) live_counters[n_counters++] = &alloc_state.live;
  pthread_mutex_unlock(&counters_lock);
}

// A thread that ends folds its counts into these (its thread-local goes).
static int64_t retired_live, retired_total;

static void retire_counter(void) {
  pthread_mutex_lock(&counters_lock);
  for (int i = 0; i < n_counters; i++)
    if (live_counters[i] == &alloc_state.live) {
      retired_live += alloc_state.live;
      retired_total += alloc_state.total;
      live_counters[i] = live_counters[--n_counters];
      break;
    }
  pthread_mutex_unlock(&counters_lock);
}

static int64_t live_allocations(void) {
  int64_t n = retired_live;
  pthread_mutex_lock(&counters_lock);
  for (int i = 0; i < n_counters; i++) n += __atomic_load_n(live_counters[i], __ATOMIC_RELAXED);
  pthread_mutex_unlock(&counters_lock);
  return n;
}

// Every allocation made so far, for `RAIN_ALLOC_STATS=1`: each counter
// registered above is the `live` of a thread's AllocState, beside its
// `total`.
static int64_t total_allocations(void) {
  int64_t n = retired_total;
  pthread_mutex_lock(&counters_lock);
  for (int i = 0; i < n_counters; i++) {
    AllocState *A = (AllocState *)((char *)live_counters[i] - offsetof(AllocState, live));
    n += __atomic_load_n(&A->total, __ATOMIC_RELAXED);
  }
  pthread_mutex_unlock(&counters_lock);
  return n;
}

__attribute__((noreturn)) static void out_of_memory(void) {
  static const char msg[] = "rain: out of memory\n";
  (void)!write(2, msg, sizeof msg - 1);
  abort();
}

// The environment, as Rust's std keeps it: `setenv` and `unsetenv` may
// move or free what `getenv` returned and `environ` itself, so a read on
// one thread while another sets a variable read freed memory (RUSTSEC-2020-0071).
// The runtime's own reads of the environment
// (`ENV`, the time zone's name, starting a process, `getaddrinfo`, which
// reads resolver settings from it) hold this lock for reading, copying what
// they keep before letting go; `ENV.set` and `ENV.delete` hold it for
// writing. C code that reads the environment directly (a C library a
// `lib` block binds, OpenSSL's `SSL_CERT_FILE`) doesn't take it, so
// setting a variable while such code runs on another thread is still
// unsafe there.
#if RAIN_ONE_THREAD
#define env_read() ((void)0)
#define env_write() ((void)0)
#define env_done() ((void)0)
#else
static pthread_rwlock_t env_lock = PTHREAD_RWLOCK_INITIALIZER;
#define env_read() pthread_rwlock_rdlock(&env_lock)
#define env_write() pthread_rwlock_wrlock(&env_lock)
#define env_done() pthread_rwlock_unlock(&env_lock)
#endif

// Whether a variable the runtime itself reads (`RAIN_*`) is set.
static int env_flag(const char *name) {
  env_read();
  int r = getenv(name) != 0;
  env_done();
  return r;
}

// ----- arenas (SPEC §10) -----

// An arena hands out memory from chunks and frees it all at once. `arena
// do` blocks push one; frees of its memory do nothing until it's released
// or reset. The compiler checks that nothing allocated in an arena outlives
// it, and picks the allocator for each value (`rain_alloc_at`).
typedef struct ArenaChunk {
  struct ArenaChunk *next;
  size_t size;
  char *data;
} ArenaChunk;

typedef struct RainArena {
  ArenaChunk *chunks;
  char *next, *end;
  int temporary;  // made by `arena do`: released, not reset, when it ends
} RainArena;

#define ARENA_CHUNK 65536
// The running fiber's arena stack is in `alloc_state` (each fiber has its
// own; a spawned fiber's arrays are made when it first enters an arena).

RainArena *rain_arena_new(void) {
  RainArena *a = calloc(1, sizeof *a);
  if (!a) out_of_memory();
  return a;
}

static void arena_release(RainArena *a) {
  ArenaChunk *c = a->chunks;
  while (c) {
    ArenaChunk *n = c->next;
    free(c->data);
    free(c);
    c = n;
  }
  a->chunks = 0;
  a->next = a->end = 0;
}

void rain_arena_free(RainArena *a) {
  if (!a) return;
  arena_release(a);
  free(a);
}

// Keeps the newest chunk for the next use, frees the rest.
static void arena_reset(RainArena *a) {
  if (!a->chunks) return;
  ArenaChunk *keep = a->chunks;
  ArenaChunk *c = keep->next;
  while (c) {
    ArenaChunk *n = c->next;
    free(c->data);
    free(c);
    c = n;
  }
  keep->next = 0;
  a->next = keep->data;
  a->end = keep->data + keep->size;
}

static void *arena_alloc(RainArena *a, size_t size) {
  // Rounding up mustn't wrap: on wasm32 a size near 4 GiB (which fits a
  // 32-bit size_t) became almost nothing, and the buffer was written past
  // its end (2026-11-03).
  if (size > SIZE_MAX - 15) out_of_memory();
  size = (size + 15) & ~(size_t)15;
  if (!a->next || (size_t)(a->end - a->next) < size) {
    size_t n = size > ARENA_CHUNK ? size : ARENA_CHUNK;
    ArenaChunk *c = malloc(sizeof *c);
    if (!c) out_of_memory();
    c->data = malloc(n);
    if (!c->data) out_of_memory();
    c->size = n;
    c->next = a->chunks;
    a->chunks = c;
    a->next = c->data;
    a->end = c->data + n;
  }
  void *p = a->next;
  a->next += size;
  return p;
}

static int arena_owns(RainArena *a, void *p) {
  for (ArenaChunk *c = a->chunks; c; c = c->next)
    if ((char *)p >= c->data && (char *)p < c->data + c->size) return 1;
  return 0;
}

void rain_arena_enter(RainArena *a) {
  if (!arena_stack) {
    arena_stack = calloc(ARENA_MAX, sizeof *arena_stack);
    arena_saved = calloc(ARENA_MAX, sizeof *arena_saved);
    if (!arena_stack || !arena_saved) out_of_memory();
  }
  if (arena_top == ARENA_MAX) {
    static const char msg[] = "rain: arena blocks nested too deeply\n";
    (void)!write(2, msg, sizeof msg - 1);
    abort();
  }
  if (!a) {
    a = rain_arena_new();
    a->temporary = 1;
  }
  arena_saved[arena_top] = alloc_level;
  arena_stack[arena_top++] = a;
  alloc_level = arena_top;
}

void rain_arena_leave(void) {
  RainArena *a = arena_stack[--arena_top];
  alloc_level = arena_saved[arena_top];
  if (a->temporary) {
    rain_arena_free(a);
  } else {
    arena_reset(a);
  }
}

// A function's arena depths count from what was active when it was called:
// it records that on entry (`rain_arena_top`, `rain_alloc_level`).
int64_t rain_arena_top(void) { return arena_top; }
int64_t rain_alloc_level(void) { return alloc_level; }

// Allocate at a function's arena depth `d` (0: what was active on entry).
void rain_alloc_at(int64_t d, int64_t base_top, int64_t base_level) {
  alloc_level = d == 0 ? (int)base_level : (int)(base_top + d);
}

// A landing pad leaves the arena blocks its function began (released, or
// reset for an explicit `Arena`), once its values are dropped (their frees
// of arena memory do nothing while the arena is on the stack), and puts
// back the allocation level it was called with.
void rain_arena_unwind(int64_t top, int64_t level) {
  while (arena_top > top) rain_arena_leave();
  alloc_level = (int)level;
}

// The arena paths stay out of line, so the common case stays small.
__attribute__((noinline, cold)) static void *arena_alloc_current(size_t size) {
  return arena_alloc(arena_stack[alloc_level - 1], size);
}

__attribute__((noinline, cold)) static int arena_free(void *p) {
  for (int i = arena_top - 1; i >= 0; i--)
    if (arena_owns(arena_stack[i], p)) return 1;
  return 0;
}

// The thread's state is looked up once per call: the default allocator's
// lists are used directly. The common case (no arena, the default
// allocator, a small block on its free list) is inlined into callers with
// no stack frame; everything else goes through these.
__attribute__((noinline)) static void *alloc_slow(size_t size) {
  if (size == 0) size = 1;
  AllocState *A = &alloc_state;
  void *p;
  if (__builtin_expect(A->level > 0, 0)) p = arena_alloc_current(size);
  else if (rain_allocator.alloc == default_alloc) p = pool_alloc(A, size);
  else p = rain_allocator.alloc(rain_allocator.ctx, size);
  if (!p) out_of_memory();
  A->live++;
  A->total++;
  return p;
}

__attribute__((noinline)) static void free_slow(void *p, size_t size) {
  AllocState *A = &alloc_state;
  A->live--;
  // An arena's memory goes when the arena does.
  if (__builtin_expect(A->top > 0, 0) && arena_free(p)) return;
  if (rain_allocator.free == default_free) pool_free(A, p, size);
  else rain_allocator.free(rain_allocator.ctx, p, size);
}

static inline void *rain_alloc(size_t size) {
  AllocState *A = &alloc_state;
  // `size - 1` wraps for 0, which the slow path rounds up to 1.
  if (RAIN_POOL && size - 1 < POOL_MAX && A->level == 0 && rain_allocator.alloc == default_alloc) {
    size_t c = (size + 15) / 16;
    void *p = A->pool_free[c];
    if (__builtin_expect(p != 0, 1)) {
      A->pool_free[c] = *(void **)p;
      A->live++;
      A->total++;
      return p;
    }
  }
  return alloc_slow(size);
}

static inline void rain_free(void *p, size_t size) {
  if (!p) return;
  if (size == 0) size = 1;  // as rain_alloc rounds it
  AllocState *A = &alloc_state;
  if (RAIN_POOL && size <= POOL_MAX && A->top == 0 && rain_allocator.free == default_free) {
    size_t c = (size + 15) / 16;
    *(void **)p = A->pool_free[c];
    A->pool_free[c] = p;
    A->live--;
    return;
  }
  free_slow(p, size);
}

// The heap boxes behind interface values (SPEC §5).
void *rain_box_alloc(int64_t size) { return rain_alloc((size_t)size); }
void rain_box_free(void *p, int64_t size) { rain_free(p, (size_t)size); }

// ----- strings -----

// A `String`: UTF-8 bytes. `cap` is the size of the owned buffer; 0 means
// the bytes are static (a literal) and are never freed. A zeroed string is
// empty (and is what a moved-out or never-assigned place holds).
typedef struct RainStr {
  char *ptr;
  int64_t len;
  int64_t cap;
} RainStr;

// A growable byte buffer used while building strings.
typedef struct Buf {
  char *ptr;
  size_t len, cap;
} Buf;

// The capacity a buffer grows to so it holds `need` bytes (or elements):
// doubling from `cap`, never past what an `int64_t` size can hold. A size
// that can't be held is out of memory, as a failed allocation is, rather
// than a wrapped size that allocates too little (security review
// 2026-10-30: `Array#resize!` with 2^61 elements wrote past a 1-byte
// buffer).
static size_t grow_cap(uint64_t cap, uint64_t need, uint64_t first) {
  uint64_t max = (uint64_t)INT64_MAX < (uint64_t)SIZE_MAX ? (uint64_t)INT64_MAX : (uint64_t)SIZE_MAX;
  if (need > max) out_of_memory();
  if (cap < first) cap = first;
  while (cap < need) cap = cap > max / 2 ? need : cap * 2;
  return (size_t)cap;
}

// `n * elem` bytes, out of memory if that doesn't fit an `int64_t` (or a
// `size_t`, on 32-bit WASM).
static size_t bytes_of(int64_t n, int64_t elem) {
  int64_t r;
  if (n < 0 || elem < 0 || __builtin_mul_overflow(n, elem, &r) || (uint64_t)r > (uint64_t)SIZE_MAX)
    out_of_memory();
  return (size_t)r;
}

static void buf_reserve(Buf *b, size_t extra) {
  if (extra <= b->cap - b->len) return;
  if ((uint64_t)extra > (uint64_t)INT64_MAX - (uint64_t)b->len) out_of_memory();
  size_t cap = grow_cap(b->cap ? (uint64_t)b->cap * 2 : 0, (uint64_t)b->len + extra, 32);
  char *p = rain_alloc(cap);
  if (b->len) memcpy(p, b->ptr, b->len);
  rain_free(b->ptr, b->cap);
  b->ptr = p;
  b->cap = cap;
}

static void buf_add(Buf *b, const char *s, size_t n) {
  buf_reserve(b, n);
  if (n) memcpy(b->ptr + b->len, s, n);
  b->len += n;
}

static void buf_cstr(Buf *b, const char *s) { buf_add(b, s, strlen(s)); }

static void buf_free(Buf *b) {
  rain_free(b->ptr, b->cap);
  b->ptr = 0;
  b->len = b->cap = 0;
}

// Moves the buffer into a string (the buffer is left empty).
static void buf_into(Buf *b, RainStr *out) {
  if (b->len == 0) {
    buf_free(b);
    out->ptr = 0;
    out->len = out->cap = 0;
    return;
  }
  out->ptr = b->ptr;
  out->len = (int64_t)b->len;
  out->cap = (int64_t)b->cap;
  b->ptr = 0;
  b->len = b->cap = 0;
}

// Copies `n` bytes, short runs inline: a call to the C library's memcpy
// (through the PLT on Linux) costs more than copying a word of a split
// line. Two overlapping loads cover any length from 1 to 16, never reading
// outside the source.
static inline void copy_bytes(char *dst, const char *src, size_t n) {
  if (n >= 8 && n <= 16) {
    uint64_t a, b;
    memcpy(&a, src, 8);
    memcpy(&b, src + n - 8, 8);
    memcpy(dst, &a, 8);
    memcpy(dst + n - 8, &b, 8);
  } else if (n >= 4 && n < 8) {
    uint32_t a, b;
    memcpy(&a, src, 4);
    memcpy(&b, src + n - 4, 4);
    memcpy(dst, &a, 4);
    memcpy(dst + n - 4, &b, 4);
  } else if (n > 0 && n < 4) {
    dst[0] = src[0];
    dst[n / 2] = src[n / 2];
    dst[n - 1] = src[n - 1];
  } else if (n) {
    memcpy(dst, src, n);
  }
}

// A copy of `n` bytes in a buffer of exactly that size (an empty string
// owns none): no growing, as most copies are never appended to.
static void str_from(RainStr *out, const char *s, size_t n) {
  if (n == 0) {
    out->ptr = 0;
    out->len = out->cap = 0;
    return;
  }
  if ((uint64_t)n > (uint64_t)INT64_MAX) out_of_memory();
  char *p = rain_alloc(n);
  copy_bytes(p, s, n);
  out->ptr = p;
  out->len = out->cap = (int64_t)n;
}

void rain_str_drop(RainStr *s) {
  // Emptied first, so the free is the last thing done (a tail call when
  // it's the slow path).
  char *p = s->ptr;
  int64_t cap = s->cap;
  s->ptr = 0;
  s->len = s->cap = 0;
  if (cap > 0) rain_free(p, (size_t)cap);
}

// A literal's copy shares its bytes, which are static and never freed (or
// written: `<<` copies a string with no buffer of its own first).
void rain_str_clone(RainStr *out, const RainStr *s) {
  if (s->cap == 0) {
    *out = *s;
    return;
  }
  str_from(out, s->ptr, (size_t)s->len);
}

// `String#clear!`: empty, keeping the buffer for what's appended next.
void rain_str_clear(RainStr *s) {
  if (s->cap == 0) s->ptr = 0;
  s->len = 0;
}

void rain_str_concat(RainStr *out, const RainStr *const *parts, int64_t n) {
  // One buffer of exactly the joined size.
  uint64_t total = 0;
  for (int64_t i = 0; i < n; i++)
    if (__builtin_add_overflow(total, (uint64_t)parts[i]->len, &total)) out_of_memory();
  if (total == 0) {
    out->ptr = 0;
    out->len = out->cap = 0;
    return;
  }
  if (total > (uint64_t)INT64_MAX) out_of_memory();
  char *p = rain_alloc((size_t)total);
  char *at = p;
  for (int64_t i = 0; i < n; i++) {
    size_t len = (size_t)parts[i]->len;
    copy_bytes(at, parts[i]->ptr, len);
    at += len;
  }
  out->ptr = p;
  out->len = out->cap = (int64_t)total;
}

void rain_str_add(RainStr *out, const RainStr *a, const RainStr *b) {
  const RainStr *parts[2] = {a, b};
  rain_str_concat(out, parts, 2);
}

// Characters: the bytes that don't continue one (10xxxxxx), those counted
// eight at a time.
int64_t rain_str_size(const RainStr *s) {
  const unsigned char *p = (const unsigned char *)s->ptr;
  int64_t len = s->len, i = 0, cont = 0;
  for (; i + 8 <= len; i += 8) {
    uint64_t w;
    memcpy(&w, p + i, 8);
    // Bit 7 of each byte that is 10xxxxxx, moved to bit 0, then summed.
    uint64_t c = ((w & ~(w << 1)) & 0x8080808080808080ull) >> 7;
    cont += (int64_t)((c * 0x0101010101010101ull) >> 56);
  }
  for (; i < len; i++) cont += (p[i] & 0xC0) == 0x80;
  return len - cont;
}

int32_t rain_str_eq(const RainStr *a, const RainStr *b) {
  return a->len == b->len && (a->len == 0 || memcmp(a->ptr, b->ptr, (size_t)a->len) == 0);
}

int32_t rain_str_cmp(const RainStr *a, const RainStr *b) {
  int64_t n = a->len < b->len ? a->len : b->len;
  int c = n ? memcmp(a->ptr, b->ptr, (size_t)n) : 0;
  if (c != 0) return c < 0 ? -1 : 1;
  return a->len < b->len ? -1 : a->len > b->len ? 1 : 0;
}

// Assumes `n >= 0`; the caller checks.
void rain_str_repeat(RainStr *out, const RainStr *s, int64_t n) {
  Buf b = {0};
  if (s->len == 0 || n <= 0) {
    buf_into(&b, out);
    return;
  }
  buf_reserve(&b, bytes_of(n, s->len));
  for (int64_t i = 0; i < n; i++) buf_add(&b, s->ptr, (size_t)s->len);
  buf_into(&b, out);
}

static void add_utf8(Buf *b, uint32_t c) {
  char t[4];
  size_t n;
  if (c < 0x80) {
    t[0] = (char)c;
    n = 1;
  } else if (c < 0x800) {
    t[0] = (char)(0xC0 | (c >> 6));
    t[1] = (char)(0x80 | (c & 0x3F));
    n = 2;
  } else if (c < 0x10000) {
    t[0] = (char)(0xE0 | (c >> 12));
    t[1] = (char)(0x80 | ((c >> 6) & 0x3F));
    t[2] = (char)(0x80 | (c & 0x3F));
    n = 3;
  } else {
    t[0] = (char)(0xF0 | (c >> 18));
    t[1] = (char)(0x80 | ((c >> 12) & 0x3F));
    t[2] = (char)(0x80 | ((c >> 6) & 0x3F));
    t[3] = (char)(0x80 | (c & 0x3F));
    n = 4;
  }
  buf_add(b, t, n);
}

void rain_char_to_s(RainStr *out, int32_t c) {
  Buf b = {0};
  add_utf8(&b, (uint32_t)c);
  buf_into(&b, out);
}

// ----- base64 -----

// The two loops of `require "base64"` that take nearly all its time, whole
// groups only: std/base64 does the rest (line breaks, padding, a group cut
// short, what isn't base64). Its `lib` block declares them, and it alone
// checks that `in` and `out` hold what they read and write.

static const char base64_alphabets[2][65] = {
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/",
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_",
};

// Each character's value plus 1, in either alphabet; 0 for the others.
static const unsigned char base64_values[256] = {
    ['A'] = 1,  ['B'] = 2,  ['C'] = 3,  ['D'] = 4,  ['E'] = 5,  ['F'] = 6,  ['G'] = 7,
    ['H'] = 8,  ['I'] = 9,  ['J'] = 10, ['K'] = 11, ['L'] = 12, ['M'] = 13, ['N'] = 14,
    ['O'] = 15, ['P'] = 16, ['Q'] = 17, ['R'] = 18, ['S'] = 19, ['T'] = 20, ['U'] = 21,
    ['V'] = 22, ['W'] = 23, ['X'] = 24, ['Y'] = 25, ['Z'] = 26, ['a'] = 27, ['b'] = 28,
    ['c'] = 29, ['d'] = 30, ['e'] = 31, ['f'] = 32, ['g'] = 33, ['h'] = 34, ['i'] = 35,
    ['j'] = 36, ['k'] = 37, ['l'] = 38, ['m'] = 39, ['n'] = 40, ['o'] = 41, ['p'] = 42,
    ['q'] = 43, ['r'] = 44, ['s'] = 45, ['t'] = 46, ['u'] = 47, ['v'] = 48, ['w'] = 49,
    ['x'] = 50, ['y'] = 51, ['z'] = 52, ['0'] = 53, ['1'] = 54, ['2'] = 55, ['3'] = 56,
    ['4'] = 57, ['5'] = 58, ['6'] = 59, ['7'] = 60, ['8'] = 61, ['9'] = 62, ['+'] = 63,
    ['-'] = 63, ['/'] = 64, ['_'] = 64,
};

// Writes `groups` groups of 3 bytes from `in + from` as 4 characters each
// at `out + to`, in the URL-safe alphabet if `urlsafe` is 1.
void rain_base64_encode(const uint8_t *in, int64_t from, int64_t groups, int32_t urlsafe,
                        uint8_t *out, int64_t to) {
  const unsigned char *letters = (const unsigned char *)base64_alphabets[urlsafe != 0];
  in += from;
  out += to;
#if defined(__ARM_NEON) && defined(__aarch64__)
  if (groups >= 16) {
    const uint8x16x4_t table = vld1q_u8_x4(letters);
    const uint8x16_t low6 = vdupq_n_u8(63);
    for (; groups >= 16; groups -= 16, in += 48, out += 64) {
      const uint8x16x3_t b = vld3q_u8(in);
      uint8x16x4_t c;
      c.val[0] = vqtbl4q_u8(table, vshrq_n_u8(b.val[0], 2));
      c.val[1] = vqtbl4q_u8(table, vandq_u8(vsliq_n_u8(vshrq_n_u8(b.val[1], 4), b.val[0], 4), low6));
      c.val[2] = vqtbl4q_u8(table, vandq_u8(vsliq_n_u8(vshrq_n_u8(b.val[2], 6), b.val[1], 2), low6));
      c.val[3] = vqtbl4q_u8(table, vandq_u8(b.val[2], low6));
      vst4q_u8(out, c);
    }
  }
#endif
  for (; groups > 0; groups--, in += 3, out += 4) {
    const uint32_t n = (uint32_t)in[0] << 16 | (uint32_t)in[1] << 8 | in[2];
    out[0] = letters[n >> 18];
    out[1] = letters[n >> 12 & 63];
    out[2] = letters[n >> 6 & 63];
    out[3] = letters[n & 63];
  }
}

// Writes the 3 bytes of each group of 4 characters from `in + from` at
// `out + to`, up to `groups` of them or the first with a character in
// neither alphabet; how many it wrote.
int64_t rain_base64_decode(const uint8_t *in, int64_t from, int64_t groups, uint8_t *out,
                           int64_t to) {
  int64_t done = 0;
  in += from;
  out += to;
#if defined(__ARM_NEON) && defined(__aarch64__)
  if (groups >= 16) {
    // A lookup outside a table's 64 gives 0, so a character is found in at
    // most one of the two halves.
    const uint8x16x4_t first = vld1q_u8_x4(base64_values), second = vld1q_u8_x4(base64_values + 64);
    const uint8x16_t half = vdupq_n_u8(64), one = vdupq_n_u8(1);
    for (; groups - done >= 16; done += 16, in += 64, out += 48) {
      const uint8x16x4_t c = vld4q_u8(in);
      uint8x16_t v[4];
      for (int i = 0; i < 4; i++)
        v[i] = vorrq_u8(vqtbl4q_u8(first, c.val[i]), vqtbl4q_u8(second, vsubq_u8(c.val[i], half)));
      if (vminvq_u8(vminq_u8(vminq_u8(v[0], v[1]), vminq_u8(v[2], v[3]))) == 0) break;
      for (int i = 0; i < 4; i++) v[i] = vsubq_u8(v[i], one);
      uint8x16x3_t b;
      b.val[0] = vsliq_n_u8(vshrq_n_u8(v[1], 4), v[0], 2);
      b.val[1] = vsliq_n_u8(vshrq_n_u8(v[2], 2), v[1], 4);
      b.val[2] = vsliq_n_u8(v[3], v[2], 6);
      vst3q_u8(out, b);
    }
  }
#endif
  for (; done < groups; done++, in += 4, out += 3) {
    const uint32_t a = base64_values[in[0]], b = base64_values[in[1]], c = base64_values[in[2]],
                   d = base64_values[in[3]];
    if (!a || !b || !c || !d) break;
    const uint32_t n = (a - 1) << 18 | (b - 1) << 12 | (c - 1) << 6 | (d - 1);
    out[0] = (uint8_t)(n >> 16);
    out[1] = (uint8_t)(n >> 8);
    out[2] = (uint8_t)n;
  }
  return done;
}

// ----- arrays -----

// An `Array(T)`: `cap` slots of `elem` bytes at `ptr`, `len` of them used.
// The compiler generates element access; these grow, shift and free.
typedef struct RainArray {
  char *ptr;
  int64_t len;
  int64_t cap;
} RainArray;

// Makes room for `extra` more elements.
// A buffer malloc made (past the small-block pools, outside arenas, with
// the default allocator) grows with realloc, which moves a big block's
// pages instead of copying them. Out of line, so small arrays' growth
// stays as it was. Whether it did.
__attribute__((noinline)) static int grow_big(RainArray *a, int64_t elem, int64_t cap) {
  if (rain_allocator.alloc != default_alloc || alloc_state.top != 0 || alloc_state.level != 0) return 0;
  char *q = realloc(a->ptr, bytes_of(cap, elem));
  if (!q) out_of_memory();
  alloc_state.total++;
  a->ptr = q;
  a->cap = cap;
  return 1;
}

void rain_array_reserve(RainArray *a, int64_t elem, int64_t extra) {
  if (extra <= a->cap - a->len) return;
  int64_t need;
  if (extra < 0 || __builtin_add_overflow(a->len, extra, &need)) out_of_memory();
  int64_t cap = (int64_t)grow_cap(a->cap ? (uint64_t)a->cap * 2 : 0, (uint64_t)need, 4);
  if (a->cap && (size_t)(a->cap * elem) > POOL_MAX && grow_big(a, elem, cap)) return;
  char *p = rain_alloc(bytes_of(cap, elem));
  if (a->len && elem) memcpy(p, a->ptr, (size_t)(a->len * elem));
  if (a->cap) rain_free(a->ptr, (size_t)(a->cap * elem));
  a->ptr = p;
  a->cap = cap;
}

// Makes the array `n` long: forgets elements past it (copy elements, so
// nothing to drop) or fills new slots with copies of `value`'s bytes.
// `n` isn't negative (checked by the caller).
void rain_array_resize(RainArray *a, int64_t elem, int64_t n, const void *value) {
  if (n > a->len) {
    rain_array_reserve(a, elem, n - a->len);
    // The new slots get copies of `value`: bytes with one memset, other
    // elements by copying what's filled so far, doubling each time (one
    // memcpy per element made a 16 KiB byte buffer cost 16,384 calls).
    if (elem == 1) {
      memset(a->ptr + a->len, *(const unsigned char *)value, (size_t)(n - a->len));
    } else if (elem) {
      char *start = (char *)a->ptr + a->len * elem;
      size_t total = (size_t)((n - a->len) * elem), done = (size_t)elem;
      memcpy(start, value, (size_t)elem);
      while (done < total) {
        size_t step = done < total - done ? done : total - done;
        memcpy(start + done, start, step);
        done += step;
      }
    }
  }
  a->len = n;
}

// Adds copies of the bytes of `count` elements at `from`, which is outside
// the array's buffer.
void rain_array_append(RainArray *a, int64_t elem, const void *from, int64_t count) {
  if (count <= 0) return;
  rain_array_reserve(a, elem, count);
  if (elem) memcpy(a->ptr + a->len * elem, from, (size_t)(count * elem));
  a->len += count;
}

// Shifts elements from `index` on one slot right (room must exist) and
// counts the new slot.
void rain_array_open_gap(RainArray *a, int64_t elem, int64_t index) {
  if (elem) memmove(a->ptr + (index + 1) * elem, a->ptr + index * elem, (size_t)((a->len - index) * elem));
  a->len++;
}

// Shifts elements after `index` one slot left, dropping slot `index`'s
// bytes (its value was moved out).
void rain_array_close_gap(RainArray *a, int64_t elem, int64_t index) {
  if (elem) memmove(a->ptr + index * elem, a->ptr + (index + 1) * elem, (size_t)((a->len - index - 1) * elem));
  a->len--;
}

// Frees the buffer (the elements were dropped already) and empties it.
void rain_array_free(RainArray *a, int64_t elem) {
  if (a->cap) rain_free(a->ptr, (size_t)(a->cap * elem));
  a->ptr = 0;
  a->len = a->cap = 0;
}

// Moves every element of `other` to the end of `a`, and frees `other`'s
// buffer (its elements have a new owner).
void rain_array_concat(RainArray *a, int64_t elem, RainArray *other) {
  rain_array_append(a, elem, other->ptr, other->len);
  rain_array_free(other, elem);
}

// Drops an `Array(String)`: each string, then the buffer, leaving it empty.
void rain_array_drop_strs(RainArray *a) {
  RainStr *e = (RainStr *)a->ptr;
  for (int64_t i = 0; i < a->len; i++)
    if (e[i].cap > 0) rain_free(e[i].ptr, (size_t)e[i].cap);
  rain_array_free(a, (int64_t)sizeof(RainStr));
}

// ----- string operations (character-indexed, as `size` counts) -----

static int is_space(char c) {
  return c == ' ' || c == '\t' || c == '\n' || c == '\v' || c == '\f' || c == '\r';
}

// The byte offset of character `chars` (the length if there are fewer).
static int64_t char_offset(const RainStr *s, int64_t chars) {
  int64_t i = 0;
  for (; i < s->len; i++) {
    if (((unsigned char)s->ptr[i] & 0xC0) != 0x80) {
      if (chars == 0) return i;
      chars--;
    }
  }
  return s->len;
}

static void push_str(RainArray *a, const char *p, size_t n) {
  rain_array_reserve(a, (int64_t)sizeof(RainStr), 1);
  RainStr *slot = (RainStr *)(a->ptr + a->len * (int64_t)sizeof(RainStr));
  str_from(slot, p, n);
  a->len++;
}

void rain_str_split_ws(RainArray *out, const RainStr *s) {
  RainArray a = {0};
  // One pass over the bytes, keeping the words found in batches of 16, so
  // a line of up to 16 words allocates its array once, at its size.
  enum { BATCH = 16 };
  int64_t from[BATCH], to[BATCH];
  int n = 0;
  const char *p = s->ptr;
  int64_t len = s->len, i = 0;
  for (;;) {
    while (i < len && is_space(p[i])) i++;
    if (i < len) {
      int64_t j = i + 1;
      while (j < len && !is_space(p[j])) j++;
      from[n] = i;
      to[n++] = j;
      i = j;
    }
    if (n == BATCH || (i >= len && n)) {
      rain_array_reserve(&a, (int64_t)sizeof(RainStr), n);
      RainStr *slot = (RainStr *)(a.ptr + a.len * (int64_t)sizeof(RainStr));
      for (int k = 0; k < n; k++) str_from(&slot[k], p + from[k], (size_t)(to[k] - from[k]));
      a.len += n;
      n = 0;
    }
    if (i >= len) break;
  }
  *out = a;
}

void rain_str_split(RainArray *out, const RainStr *s, const RainStr *sep) {
  RainArray a = {0};
  if (sep->len == 0) {
    // Every character on its own.
    int64_t i = 0;
    while (i < s->len) {
      int64_t j = i + 1;
      while (j < s->len && ((unsigned char)s->ptr[j] & 0xC0) == 0x80) j++;
      push_str(&a, s->ptr + i, (size_t)(j - i));
      i = j;
    }
    *out = a;
    return;
  }
  int64_t start = 0, i = 0;
  while (i + sep->len <= s->len) {
    if (memcmp(s->ptr + i, sep->ptr, (size_t)sep->len) == 0) {
      push_str(&a, s->ptr + start, (size_t)(i - start));
      i += sep->len;
      start = i;
    } else {
      i++;
    }
  }
  push_str(&a, s->ptr + start, (size_t)(s->len - start));
  *out = a;
}

void rain_str_lines(RainArray *out, const RainStr *s) {
  RainArray a = {0};
  int64_t start = 0;
  for (int64_t i = 0; i <= s->len; i++) {
    if (i == s->len || s->ptr[i] == '\n') {
      if (i == s->len && start == s->len) break;
      int64_t end = i;
      if (i < s->len && end > start && s->ptr[end - 1] == '\r') end--;
      push_str(&a, s->ptr + start, (size_t)(end - start));
      start = i + 1;
    }
  }
  *out = a;
}

// The character at `p`, with `left` bytes there (at least 1), and its
// length in `*n`. Strings hold valid UTF-8 (ARGV and every input are made
// so), so a sequence never runs past the end; if one did, it reads as
// U+FFFD to the end rather than past it (security review finding 28).
static uint32_t decode_utf8(const unsigned char *p, int64_t left, int64_t *n) {
  int64_t need = p[0] < 0x80 ? 1 : p[0] < 0xE0 ? 2 : p[0] < 0xF0 ? 3 : 4;
  if (need > left) {
    *n = left;
    return 0xFFFD;
  }
  if (p[0] < 0x80) { *n = 1; return p[0]; }
  if (p[0] < 0xE0) { *n = 2; return ((uint32_t)(p[0] & 0x1F) << 6) | (p[1] & 0x3F); }
  if (p[0] < 0xF0) {
    *n = 3;
    return ((uint32_t)(p[0] & 0x0F) << 12) | ((uint32_t)(p[1] & 0x3F) << 6) | (p[2] & 0x3F);
  }
  *n = 4;
  return ((uint32_t)(p[0] & 0x07) << 18) | ((uint32_t)(p[1] & 0x3F) << 12) |
         ((uint32_t)(p[2] & 0x3F) << 6) | (p[3] & 0x3F);
}

void rain_str_chars(RainArray *out, const RainStr *s) {
  RainArray a = {0};
  int64_t i = 0;
  while (i < s->len) {
    int64_t n;
    uint32_t c = decode_utf8((const unsigned char *)s->ptr + i, s->len - i, &n);
    rain_array_reserve(&a, 4, 1);
    ((int32_t *)a.ptr)[a.len++] = (int32_t)c;
    i += n;
  }
  *out = a;
}

int32_t rain_str_includes(const RainStr *s, const RainStr *sub) {
  if (sub->len == 0) return 1;
  for (int64_t i = 0; i + sub->len <= s->len; i++)
    if (memcmp(s->ptr + i, sub->ptr, (size_t)sub->len) == 0) return 1;
  return 0;
}

// The character index where `sub` first starts in `s`, or -1.
int64_t rain_str_index(const RainStr *s, const RainStr *sub) {
  for (int64_t i = 0; i + sub->len <= s->len; i++) {
    if (sub->len == 0 || memcmp(s->ptr + i, sub->ptr, (size_t)sub->len) == 0) {
      int64_t chars = 0;
      for (int64_t j = 0; j < i; j++)
        if (((unsigned char)s->ptr[j] & 0xC0) != 0x80) chars++;
      return chars;
    }
  }
  return -1;
}

// A NUL-terminated copy of `s` for a C call (any NUL bytes inside are left
// out, as in the interpreter), freed after the call.
char *rain_str_cstr(const RainStr *s) {
  char *c = malloc((size_t)s->len + 1);
  if (!c) out_of_memory();
  size_t n = 0;
  for (int64_t i = 0; i < s->len; i++)
    if (s->ptr[i]) c[n++] = s->ptr[i];
  c[n] = 0;
  return c;
}

void rain_cstr_free(char *c) { free(c); }

static size_t utf8_lossy(Buf *b, const unsigned char *p, size_t n, int last);

// `String.from_c`: a copy of a NUL-terminated C string, with invalid UTF-8
// replaced by U+FFFD.
void rain_str_from_c(RainStr *out, const char *p) {
  Buf b = {0};
  utf8_lossy(&b, (const unsigned char *)p, strlen(p), 1);
  buf_into(&b, out);
}

// `String#bytes`: a copy of the UTF-8 bytes.
void rain_str_bytes(RainArray *out, const RainStr *s) {
  RainArray a = {0};
  if (s->len) {
    rain_array_reserve(&a, 1, s->len);
    memcpy(a.ptr, s->ptr, (size_t)s->len);
    a.len = s->len;
  }
  *out = a;
}

// `String.from_bytes`: a copy, with invalid UTF-8 replaced by U+FFFD.
void rain_str_from_bytes(RainStr *out, const RainArray *bytes) {
  Buf b = {0};
  utf8_lossy(&b, (const unsigned char *)bytes->ptr, (size_t)bytes->len, 1);
  buf_into(&b, out);
}

int32_t rain_str_starts_with(const RainStr *s, const RainStr *p) {
  return p->len <= s->len && (p->len == 0 || memcmp(s->ptr, p->ptr, (size_t)p->len) == 0);
}

int32_t rain_str_ends_with(const RainStr *s, const RainStr *p) {
  return p->len <= s->len &&
         (p->len == 0 || memcmp(s->ptr + s->len - p->len, p->ptr, (size_t)p->len) == 0);
}

void rain_str_strip(RainStr *out, const RainStr *s) {
  int64_t i = 0, j = s->len;
  while (i < j && is_space(s->ptr[i])) i++;
  while (j > i && is_space(s->ptr[j - 1])) j--;
  str_from(out, s->ptr + i, (size_t)(j - i));
}

// `String#<<`: appends in place, growing (or first owning) the buffer.
void rain_str_append(RainStr *s, const RainStr *o) {
  if (o->len == 0) return;
  int64_t need;
  if (__builtin_add_overflow(s->len, o->len, &need)) out_of_memory();
  if (s->cap < need) {
    int64_t cap = (int64_t)grow_cap(s->cap > 0 ? (uint64_t)s->cap : 0, (uint64_t)need, 16);
    char *p = rain_alloc((size_t)cap);
    if (s->len) memcpy(p, s->ptr, (size_t)s->len);
    if (s->cap > 0) rain_free(s->ptr, (size_t)s->cap);
    s->ptr = p;
    s->cap = cap;
  }
  memcpy(s->ptr + s->len, o->ptr, (size_t)o->len);
  s->len = need;
}

// FNV-1a over the bytes (`String#bytes_hash`).
/* The process's random hash key: `Hash` and `Set`
   start each key's hasher from it (`String.hash_key`), so an attacker who
   doesn't know it can't choose keys that land in one slot. Set before
   `main` runs, in programs, test binaries, libraries and WASM modules. */
int64_t rain_hash_key = 0;

__attribute__((constructor)) static void hash_key_init(void) {
  uint64_t k = 0;
  if (getentropy(&k, sizeof k) != 0) {
    /* No entropy: the clock and an address, which ASLR moves. */
#if RAIN_WINDOWS
    k = (uint64_t)win_clock_real() * 0x9e3779b97f4a7c15ull ^ (uint64_t)(uintptr_t)&k;
#else
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    k = (uint64_t)ts.tv_nsec * 0x9e3779b97f4a7c15ull ^ (uint64_t)(uintptr_t)&k ^
        (uint64_t)ts.tv_sec;
#endif
  }
  rain_hash_key = (int64_t)k;
}

/* MurmurHash3's 64-bit finalizer: a bijection in which every input bit
   changes about half the output bits. `Hasher#write!` (std/core/hash.rn)
   applies the same mix. */
static inline uint64_t hash_mix(uint64_t x) {
  x ^= x >> 33;
  x *= 0xff51afd7ed558ccdull;
  x ^= x >> 33;
  x *= 0xc4ceb9fe1a85ec53ull;
  x ^= x >> 33;
  return x;
}

/* The bytes of `s`, eight at a time, mixed into `seed`: `String#hash`.
   Each step is a bijection of the state, so two strings of one length
   collide only through states that depend on the seed; a key nobody
   outside knows gives keys nobody can make collide on purpose (unlike
   FNV-1a, where colliding strings can be made offline). */
int64_t rain_str_hash_seeded(const RainStr *s, int64_t seed) {
  uint64_t v = (uint64_t)seed ^ ((uint64_t)s->len * 0x9e3779b97f4a7c15ull);
  const unsigned char *p = (const unsigned char *)s->ptr;
  int64_t n = s->len, i = 0;
  for (; i + 8 <= n; i += 8) {
    uint64_t w;
    memcpy(&w, p + i, 8);
    v = hash_mix(v ^ w);
  }
  uint64_t w = 0;
  for (int k = 0; i + k < n; k++) w |= (uint64_t)p[i + k] << (8 * k);
  return (int64_t)hash_mix(v ^ w ^ 0x80);
}

int64_t rain_str_hash(const RainStr *s) {
  uint64_t h = 0xcbf29ce484222325ull;
  for (int64_t i = 0; i < s->len; i++) h = (h ^ (unsigned char)s->ptr[i]) * 0x100000001b3ull;
  return (int64_t)h;
}

// BEGIN CASE TABLES (generated by crates/driver/tests/case_gen.rs)
static const uint32_t case_upper[1580][4] = {
  {0x61, 0x41, 0x0, 0x0},
  {0x62, 0x42, 0x0, 0x0},
  {0x63, 0x43, 0x0, 0x0},
  {0x64, 0x44, 0x0, 0x0},
  {0x65, 0x45, 0x0, 0x0},
  {0x66, 0x46, 0x0, 0x0},
  {0x67, 0x47, 0x0, 0x0},
  {0x68, 0x48, 0x0, 0x0},
  {0x69, 0x49, 0x0, 0x0},
  {0x6a, 0x4a, 0x0, 0x0},
  {0x6b, 0x4b, 0x0, 0x0},
  {0x6c, 0x4c, 0x0, 0x0},
  {0x6d, 0x4d, 0x0, 0x0},
  {0x6e, 0x4e, 0x0, 0x0},
  {0x6f, 0x4f, 0x0, 0x0},
  {0x70, 0x50, 0x0, 0x0},
  {0x71, 0x51, 0x0, 0x0},
  {0x72, 0x52, 0x0, 0x0},
  {0x73, 0x53, 0x0, 0x0},
  {0x74, 0x54, 0x0, 0x0},
  {0x75, 0x55, 0x0, 0x0},
  {0x76, 0x56, 0x0, 0x0},
  {0x77, 0x57, 0x0, 0x0},
  {0x78, 0x58, 0x0, 0x0},
  {0x79, 0x59, 0x0, 0x0},
  {0x7a, 0x5a, 0x0, 0x0},
  {0xb5, 0x39c, 0x0, 0x0},
  {0xdf, 0x53, 0x53, 0x0},
  {0xe0, 0xc0, 0x0, 0x0},
  {0xe1, 0xc1, 0x0, 0x0},
  {0xe2, 0xc2, 0x0, 0x0},
  {0xe3, 0xc3, 0x0, 0x0},
  {0xe4, 0xc4, 0x0, 0x0},
  {0xe5, 0xc5, 0x0, 0x0},
  {0xe6, 0xc6, 0x0, 0x0},
  {0xe7, 0xc7, 0x0, 0x0},
  {0xe8, 0xc8, 0x0, 0x0},
  {0xe9, 0xc9, 0x0, 0x0},
  {0xea, 0xca, 0x0, 0x0},
  {0xeb, 0xcb, 0x0, 0x0},
  {0xec, 0xcc, 0x0, 0x0},
  {0xed, 0xcd, 0x0, 0x0},
  {0xee, 0xce, 0x0, 0x0},
  {0xef, 0xcf, 0x0, 0x0},
  {0xf0, 0xd0, 0x0, 0x0},
  {0xf1, 0xd1, 0x0, 0x0},
  {0xf2, 0xd2, 0x0, 0x0},
  {0xf3, 0xd3, 0x0, 0x0},
  {0xf4, 0xd4, 0x0, 0x0},
  {0xf5, 0xd5, 0x0, 0x0},
  {0xf6, 0xd6, 0x0, 0x0},
  {0xf8, 0xd8, 0x0, 0x0},
  {0xf9, 0xd9, 0x0, 0x0},
  {0xfa, 0xda, 0x0, 0x0},
  {0xfb, 0xdb, 0x0, 0x0},
  {0xfc, 0xdc, 0x0, 0x0},
  {0xfd, 0xdd, 0x0, 0x0},
  {0xfe, 0xde, 0x0, 0x0},
  {0xff, 0x178, 0x0, 0x0},
  {0x101, 0x100, 0x0, 0x0},
  {0x103, 0x102, 0x0, 0x0},
  {0x105, 0x104, 0x0, 0x0},
  {0x107, 0x106, 0x0, 0x0},
  {0x109, 0x108, 0x0, 0x0},
  {0x10b, 0x10a, 0x0, 0x0},
  {0x10d, 0x10c, 0x0, 0x0},
  {0x10f, 0x10e, 0x0, 0x0},
  {0x111, 0x110, 0x0, 0x0},
  {0x113, 0x112, 0x0, 0x0},
  {0x115, 0x114, 0x0, 0x0},
  {0x117, 0x116, 0x0, 0x0},
  {0x119, 0x118, 0x0, 0x0},
  {0x11b, 0x11a, 0x0, 0x0},
  {0x11d, 0x11c, 0x0, 0x0},
  {0x11f, 0x11e, 0x0, 0x0},
  {0x121, 0x120, 0x0, 0x0},
  {0x123, 0x122, 0x0, 0x0},
  {0x125, 0x124, 0x0, 0x0},
  {0x127, 0x126, 0x0, 0x0},
  {0x129, 0x128, 0x0, 0x0},
  {0x12b, 0x12a, 0x0, 0x0},
  {0x12d, 0x12c, 0x0, 0x0},
  {0x12f, 0x12e, 0x0, 0x0},
  {0x131, 0x49, 0x0, 0x0},
  {0x133, 0x132, 0x0, 0x0},
  {0x135, 0x134, 0x0, 0x0},
  {0x137, 0x136, 0x0, 0x0},
  {0x13a, 0x139, 0x0, 0x0},
  {0x13c, 0x13b, 0x0, 0x0},
  {0x13e, 0x13d, 0x0, 0x0},
  {0x140, 0x13f, 0x0, 0x0},
  {0x142, 0x141, 0x0, 0x0},
  {0x144, 0x143, 0x0, 0x0},
  {0x146, 0x145, 0x0, 0x0},
  {0x148, 0x147, 0x0, 0x0},
  {0x149, 0x2bc, 0x4e, 0x0},
  {0x14b, 0x14a, 0x0, 0x0},
  {0x14d, 0x14c, 0x0, 0x0},
  {0x14f, 0x14e, 0x0, 0x0},
  {0x151, 0x150, 0x0, 0x0},
  {0x153, 0x152, 0x0, 0x0},
  {0x155, 0x154, 0x0, 0x0},
  {0x157, 0x156, 0x0, 0x0},
  {0x159, 0x158, 0x0, 0x0},
  {0x15b, 0x15a, 0x0, 0x0},
  {0x15d, 0x15c, 0x0, 0x0},
  {0x15f, 0x15e, 0x0, 0x0},
  {0x161, 0x160, 0x0, 0x0},
  {0x163, 0x162, 0x0, 0x0},
  {0x165, 0x164, 0x0, 0x0},
  {0x167, 0x166, 0x0, 0x0},
  {0x169, 0x168, 0x0, 0x0},
  {0x16b, 0x16a, 0x0, 0x0},
  {0x16d, 0x16c, 0x0, 0x0},
  {0x16f, 0x16e, 0x0, 0x0},
  {0x171, 0x170, 0x0, 0x0},
  {0x173, 0x172, 0x0, 0x0},
  {0x175, 0x174, 0x0, 0x0},
  {0x177, 0x176, 0x0, 0x0},
  {0x17a, 0x179, 0x0, 0x0},
  {0x17c, 0x17b, 0x0, 0x0},
  {0x17e, 0x17d, 0x0, 0x0},
  {0x17f, 0x53, 0x0, 0x0},
  {0x180, 0x243, 0x0, 0x0},
  {0x183, 0x182, 0x0, 0x0},
  {0x185, 0x184, 0x0, 0x0},
  {0x188, 0x187, 0x0, 0x0},
  {0x18c, 0x18b, 0x0, 0x0},
  {0x192, 0x191, 0x0, 0x0},
  {0x195, 0x1f6, 0x0, 0x0},
  {0x199, 0x198, 0x0, 0x0},
  {0x19a, 0x23d, 0x0, 0x0},
  {0x19b, 0xa7dc, 0x0, 0x0},
  {0x19e, 0x220, 0x0, 0x0},
  {0x1a1, 0x1a0, 0x0, 0x0},
  {0x1a3, 0x1a2, 0x0, 0x0},
  {0x1a5, 0x1a4, 0x0, 0x0},
  {0x1a8, 0x1a7, 0x0, 0x0},
  {0x1ad, 0x1ac, 0x0, 0x0},
  {0x1b0, 0x1af, 0x0, 0x0},
  {0x1b4, 0x1b3, 0x0, 0x0},
  {0x1b6, 0x1b5, 0x0, 0x0},
  {0x1b9, 0x1b8, 0x0, 0x0},
  {0x1bd, 0x1bc, 0x0, 0x0},
  {0x1bf, 0x1f7, 0x0, 0x0},
  {0x1c5, 0x1c4, 0x0, 0x0},
  {0x1c6, 0x1c4, 0x0, 0x0},
  {0x1c8, 0x1c7, 0x0, 0x0},
  {0x1c9, 0x1c7, 0x0, 0x0},
  {0x1cb, 0x1ca, 0x0, 0x0},
  {0x1cc, 0x1ca, 0x0, 0x0},
  {0x1ce, 0x1cd, 0x0, 0x0},
  {0x1d0, 0x1cf, 0x0, 0x0},
  {0x1d2, 0x1d1, 0x0, 0x0},
  {0x1d4, 0x1d3, 0x0, 0x0},
  {0x1d6, 0x1d5, 0x0, 0x0},
  {0x1d8, 0x1d7, 0x0, 0x0},
  {0x1da, 0x1d9, 0x0, 0x0},
  {0x1dc, 0x1db, 0x0, 0x0},
  {0x1dd, 0x18e, 0x0, 0x0},
  {0x1df, 0x1de, 0x0, 0x0},
  {0x1e1, 0x1e0, 0x0, 0x0},
  {0x1e3, 0x1e2, 0x0, 0x0},
  {0x1e5, 0x1e4, 0x0, 0x0},
  {0x1e7, 0x1e6, 0x0, 0x0},
  {0x1e9, 0x1e8, 0x0, 0x0},
  {0x1eb, 0x1ea, 0x0, 0x0},
  {0x1ed, 0x1ec, 0x0, 0x0},
  {0x1ef, 0x1ee, 0x0, 0x0},
  {0x1f0, 0x4a, 0x30c, 0x0},
  {0x1f2, 0x1f1, 0x0, 0x0},
  {0x1f3, 0x1f1, 0x0, 0x0},
  {0x1f5, 0x1f4, 0x0, 0x0},
  {0x1f9, 0x1f8, 0x0, 0x0},
  {0x1fb, 0x1fa, 0x0, 0x0},
  {0x1fd, 0x1fc, 0x0, 0x0},
  {0x1ff, 0x1fe, 0x0, 0x0},
  {0x201, 0x200, 0x0, 0x0},
  {0x203, 0x202, 0x0, 0x0},
  {0x205, 0x204, 0x0, 0x0},
  {0x207, 0x206, 0x0, 0x0},
  {0x209, 0x208, 0x0, 0x0},
  {0x20b, 0x20a, 0x0, 0x0},
  {0x20d, 0x20c, 0x0, 0x0},
  {0x20f, 0x20e, 0x0, 0x0},
  {0x211, 0x210, 0x0, 0x0},
  {0x213, 0x212, 0x0, 0x0},
  {0x215, 0x214, 0x0, 0x0},
  {0x217, 0x216, 0x0, 0x0},
  {0x219, 0x218, 0x0, 0x0},
  {0x21b, 0x21a, 0x0, 0x0},
  {0x21d, 0x21c, 0x0, 0x0},
  {0x21f, 0x21e, 0x0, 0x0},
  {0x223, 0x222, 0x0, 0x0},
  {0x225, 0x224, 0x0, 0x0},
  {0x227, 0x226, 0x0, 0x0},
  {0x229, 0x228, 0x0, 0x0},
  {0x22b, 0x22a, 0x0, 0x0},
  {0x22d, 0x22c, 0x0, 0x0},
  {0x22f, 0x22e, 0x0, 0x0},
  {0x231, 0x230, 0x0, 0x0},
  {0x233, 0x232, 0x0, 0x0},
  {0x23c, 0x23b, 0x0, 0x0},
  {0x23f, 0x2c7e, 0x0, 0x0},
  {0x240, 0x2c7f, 0x0, 0x0},
  {0x242, 0x241, 0x0, 0x0},
  {0x247, 0x246, 0x0, 0x0},
  {0x249, 0x248, 0x0, 0x0},
  {0x24b, 0x24a, 0x0, 0x0},
  {0x24d, 0x24c, 0x0, 0x0},
  {0x24f, 0x24e, 0x0, 0x0},
  {0x250, 0x2c6f, 0x0, 0x0},
  {0x251, 0x2c6d, 0x0, 0x0},
  {0x252, 0x2c70, 0x0, 0x0},
  {0x253, 0x181, 0x0, 0x0},
  {0x254, 0x186, 0x0, 0x0},
  {0x256, 0x189, 0x0, 0x0},
  {0x257, 0x18a, 0x0, 0x0},
  {0x259, 0x18f, 0x0, 0x0},
  {0x25b, 0x190, 0x0, 0x0},
  {0x25c, 0xa7ab, 0x0, 0x0},
  {0x260, 0x193, 0x0, 0x0},
  {0x261, 0xa7ac, 0x0, 0x0},
  {0x263, 0x194, 0x0, 0x0},
  {0x264, 0xa7cb, 0x0, 0x0},
  {0x265, 0xa78d, 0x0, 0x0},
  {0x266, 0xa7aa, 0x0, 0x0},
  {0x268, 0x197, 0x0, 0x0},
  {0x269, 0x196, 0x0, 0x0},
  {0x26a, 0xa7ae, 0x0, 0x0},
  {0x26b, 0x2c62, 0x0, 0x0},
  {0x26c, 0xa7ad, 0x0, 0x0},
  {0x26f, 0x19c, 0x0, 0x0},
  {0x271, 0x2c6e, 0x0, 0x0},
  {0x272, 0x19d, 0x0, 0x0},
  {0x275, 0x19f, 0x0, 0x0},
  {0x27d, 0x2c64, 0x0, 0x0},
  {0x280, 0x1a6, 0x0, 0x0},
  {0x282, 0xa7c5, 0x0, 0x0},
  {0x283, 0x1a9, 0x0, 0x0},
  {0x287, 0xa7b1, 0x0, 0x0},
  {0x288, 0x1ae, 0x0, 0x0},
  {0x289, 0x244, 0x0, 0x0},
  {0x28a, 0x1b1, 0x0, 0x0},
  {0x28b, 0x1b2, 0x0, 0x0},
  {0x28c, 0x245, 0x0, 0x0},
  {0x292, 0x1b7, 0x0, 0x0},
  {0x29d, 0xa7b2, 0x0, 0x0},
  {0x29e, 0xa7b0, 0x0, 0x0},
  {0x345, 0x399, 0x0, 0x0},
  {0x371, 0x370, 0x0, 0x0},
  {0x373, 0x372, 0x0, 0x0},
  {0x377, 0x376, 0x0, 0x0},
  {0x37b, 0x3fd, 0x0, 0x0},
  {0x37c, 0x3fe, 0x0, 0x0},
  {0x37d, 0x3ff, 0x0, 0x0},
  {0x390, 0x399, 0x308, 0x301},
  {0x3ac, 0x386, 0x0, 0x0},
  {0x3ad, 0x388, 0x0, 0x0},
  {0x3ae, 0x389, 0x0, 0x0},
  {0x3af, 0x38a, 0x0, 0x0},
  {0x3b0, 0x3a5, 0x308, 0x301},
  {0x3b1, 0x391, 0x0, 0x0},
  {0x3b2, 0x392, 0x0, 0x0},
  {0x3b3, 0x393, 0x0, 0x0},
  {0x3b4, 0x394, 0x0, 0x0},
  {0x3b5, 0x395, 0x0, 0x0},
  {0x3b6, 0x396, 0x0, 0x0},
  {0x3b7, 0x397, 0x0, 0x0},
  {0x3b8, 0x398, 0x0, 0x0},
  {0x3b9, 0x399, 0x0, 0x0},
  {0x3ba, 0x39a, 0x0, 0x0},
  {0x3bb, 0x39b, 0x0, 0x0},
  {0x3bc, 0x39c, 0x0, 0x0},
  {0x3bd, 0x39d, 0x0, 0x0},
  {0x3be, 0x39e, 0x0, 0x0},
  {0x3bf, 0x39f, 0x0, 0x0},
  {0x3c0, 0x3a0, 0x0, 0x0},
  {0x3c1, 0x3a1, 0x0, 0x0},
  {0x3c2, 0x3a3, 0x0, 0x0},
  {0x3c3, 0x3a3, 0x0, 0x0},
  {0x3c4, 0x3a4, 0x0, 0x0},
  {0x3c5, 0x3a5, 0x0, 0x0},
  {0x3c6, 0x3a6, 0x0, 0x0},
  {0x3c7, 0x3a7, 0x0, 0x0},
  {0x3c8, 0x3a8, 0x0, 0x0},
  {0x3c9, 0x3a9, 0x0, 0x0},
  {0x3ca, 0x3aa, 0x0, 0x0},
  {0x3cb, 0x3ab, 0x0, 0x0},
  {0x3cc, 0x38c, 0x0, 0x0},
  {0x3cd, 0x38e, 0x0, 0x0},
  {0x3ce, 0x38f, 0x0, 0x0},
  {0x3d0, 0x392, 0x0, 0x0},
  {0x3d1, 0x398, 0x0, 0x0},
  {0x3d5, 0x3a6, 0x0, 0x0},
  {0x3d6, 0x3a0, 0x0, 0x0},
  {0x3d7, 0x3cf, 0x0, 0x0},
  {0x3d9, 0x3d8, 0x0, 0x0},
  {0x3db, 0x3da, 0x0, 0x0},
  {0x3dd, 0x3dc, 0x0, 0x0},
  {0x3df, 0x3de, 0x0, 0x0},
  {0x3e1, 0x3e0, 0x0, 0x0},
  {0x3e3, 0x3e2, 0x0, 0x0},
  {0x3e5, 0x3e4, 0x0, 0x0},
  {0x3e7, 0x3e6, 0x0, 0x0},
  {0x3e9, 0x3e8, 0x0, 0x0},
  {0x3eb, 0x3ea, 0x0, 0x0},
  {0x3ed, 0x3ec, 0x0, 0x0},
  {0x3ef, 0x3ee, 0x0, 0x0},
  {0x3f0, 0x39a, 0x0, 0x0},
  {0x3f1, 0x3a1, 0x0, 0x0},
  {0x3f2, 0x3f9, 0x0, 0x0},
  {0x3f3, 0x37f, 0x0, 0x0},
  {0x3f5, 0x395, 0x0, 0x0},
  {0x3f8, 0x3f7, 0x0, 0x0},
  {0x3fb, 0x3fa, 0x0, 0x0},
  {0x430, 0x410, 0x0, 0x0},
  {0x431, 0x411, 0x0, 0x0},
  {0x432, 0x412, 0x0, 0x0},
  {0x433, 0x413, 0x0, 0x0},
  {0x434, 0x414, 0x0, 0x0},
  {0x435, 0x415, 0x0, 0x0},
  {0x436, 0x416, 0x0, 0x0},
  {0x437, 0x417, 0x0, 0x0},
  {0x438, 0x418, 0x0, 0x0},
  {0x439, 0x419, 0x0, 0x0},
  {0x43a, 0x41a, 0x0, 0x0},
  {0x43b, 0x41b, 0x0, 0x0},
  {0x43c, 0x41c, 0x0, 0x0},
  {0x43d, 0x41d, 0x0, 0x0},
  {0x43e, 0x41e, 0x0, 0x0},
  {0x43f, 0x41f, 0x0, 0x0},
  {0x440, 0x420, 0x0, 0x0},
  {0x441, 0x421, 0x0, 0x0},
  {0x442, 0x422, 0x0, 0x0},
  {0x443, 0x423, 0x0, 0x0},
  {0x444, 0x424, 0x0, 0x0},
  {0x445, 0x425, 0x0, 0x0},
  {0x446, 0x426, 0x0, 0x0},
  {0x447, 0x427, 0x0, 0x0},
  {0x448, 0x428, 0x0, 0x0},
  {0x449, 0x429, 0x0, 0x0},
  {0x44a, 0x42a, 0x0, 0x0},
  {0x44b, 0x42b, 0x0, 0x0},
  {0x44c, 0x42c, 0x0, 0x0},
  {0x44d, 0x42d, 0x0, 0x0},
  {0x44e, 0x42e, 0x0, 0x0},
  {0x44f, 0x42f, 0x0, 0x0},
  {0x450, 0x400, 0x0, 0x0},
  {0x451, 0x401, 0x0, 0x0},
  {0x452, 0x402, 0x0, 0x0},
  {0x453, 0x403, 0x0, 0x0},
  {0x454, 0x404, 0x0, 0x0},
  {0x455, 0x405, 0x0, 0x0},
  {0x456, 0x406, 0x0, 0x0},
  {0x457, 0x407, 0x0, 0x0},
  {0x458, 0x408, 0x0, 0x0},
  {0x459, 0x409, 0x0, 0x0},
  {0x45a, 0x40a, 0x0, 0x0},
  {0x45b, 0x40b, 0x0, 0x0},
  {0x45c, 0x40c, 0x0, 0x0},
  {0x45d, 0x40d, 0x0, 0x0},
  {0x45e, 0x40e, 0x0, 0x0},
  {0x45f, 0x40f, 0x0, 0x0},
  {0x461, 0x460, 0x0, 0x0},
  {0x463, 0x462, 0x0, 0x0},
  {0x465, 0x464, 0x0, 0x0},
  {0x467, 0x466, 0x0, 0x0},
  {0x469, 0x468, 0x0, 0x0},
  {0x46b, 0x46a, 0x0, 0x0},
  {0x46d, 0x46c, 0x0, 0x0},
  {0x46f, 0x46e, 0x0, 0x0},
  {0x471, 0x470, 0x0, 0x0},
  {0x473, 0x472, 0x0, 0x0},
  {0x475, 0x474, 0x0, 0x0},
  {0x477, 0x476, 0x0, 0x0},
  {0x479, 0x478, 0x0, 0x0},
  {0x47b, 0x47a, 0x0, 0x0},
  {0x47d, 0x47c, 0x0, 0x0},
  {0x47f, 0x47e, 0x0, 0x0},
  {0x481, 0x480, 0x0, 0x0},
  {0x48b, 0x48a, 0x0, 0x0},
  {0x48d, 0x48c, 0x0, 0x0},
  {0x48f, 0x48e, 0x0, 0x0},
  {0x491, 0x490, 0x0, 0x0},
  {0x493, 0x492, 0x0, 0x0},
  {0x495, 0x494, 0x0, 0x0},
  {0x497, 0x496, 0x0, 0x0},
  {0x499, 0x498, 0x0, 0x0},
  {0x49b, 0x49a, 0x0, 0x0},
  {0x49d, 0x49c, 0x0, 0x0},
  {0x49f, 0x49e, 0x0, 0x0},
  {0x4a1, 0x4a0, 0x0, 0x0},
  {0x4a3, 0x4a2, 0x0, 0x0},
  {0x4a5, 0x4a4, 0x0, 0x0},
  {0x4a7, 0x4a6, 0x0, 0x0},
  {0x4a9, 0x4a8, 0x0, 0x0},
  {0x4ab, 0x4aa, 0x0, 0x0},
  {0x4ad, 0x4ac, 0x0, 0x0},
  {0x4af, 0x4ae, 0x0, 0x0},
  {0x4b1, 0x4b0, 0x0, 0x0},
  {0x4b3, 0x4b2, 0x0, 0x0},
  {0x4b5, 0x4b4, 0x0, 0x0},
  {0x4b7, 0x4b6, 0x0, 0x0},
  {0x4b9, 0x4b8, 0x0, 0x0},
  {0x4bb, 0x4ba, 0x0, 0x0},
  {0x4bd, 0x4bc, 0x0, 0x0},
  {0x4bf, 0x4be, 0x0, 0x0},
  {0x4c2, 0x4c1, 0x0, 0x0},
  {0x4c4, 0x4c3, 0x0, 0x0},
  {0x4c6, 0x4c5, 0x0, 0x0},
  {0x4c8, 0x4c7, 0x0, 0x0},
  {0x4ca, 0x4c9, 0x0, 0x0},
  {0x4cc, 0x4cb, 0x0, 0x0},
  {0x4ce, 0x4cd, 0x0, 0x0},
  {0x4cf, 0x4c0, 0x0, 0x0},
  {0x4d1, 0x4d0, 0x0, 0x0},
  {0x4d3, 0x4d2, 0x0, 0x0},
  {0x4d5, 0x4d4, 0x0, 0x0},
  {0x4d7, 0x4d6, 0x0, 0x0},
  {0x4d9, 0x4d8, 0x0, 0x0},
  {0x4db, 0x4da, 0x0, 0x0},
  {0x4dd, 0x4dc, 0x0, 0x0},
  {0x4df, 0x4de, 0x0, 0x0},
  {0x4e1, 0x4e0, 0x0, 0x0},
  {0x4e3, 0x4e2, 0x0, 0x0},
  {0x4e5, 0x4e4, 0x0, 0x0},
  {0x4e7, 0x4e6, 0x0, 0x0},
  {0x4e9, 0x4e8, 0x0, 0x0},
  {0x4eb, 0x4ea, 0x0, 0x0},
  {0x4ed, 0x4ec, 0x0, 0x0},
  {0x4ef, 0x4ee, 0x0, 0x0},
  {0x4f1, 0x4f0, 0x0, 0x0},
  {0x4f3, 0x4f2, 0x0, 0x0},
  {0x4f5, 0x4f4, 0x0, 0x0},
  {0x4f7, 0x4f6, 0x0, 0x0},
  {0x4f9, 0x4f8, 0x0, 0x0},
  {0x4fb, 0x4fa, 0x0, 0x0},
  {0x4fd, 0x4fc, 0x0, 0x0},
  {0x4ff, 0x4fe, 0x0, 0x0},
  {0x501, 0x500, 0x0, 0x0},
  {0x503, 0x502, 0x0, 0x0},
  {0x505, 0x504, 0x0, 0x0},
  {0x507, 0x506, 0x0, 0x0},
  {0x509, 0x508, 0x0, 0x0},
  {0x50b, 0x50a, 0x0, 0x0},
  {0x50d, 0x50c, 0x0, 0x0},
  {0x50f, 0x50e, 0x0, 0x0},
  {0x511, 0x510, 0x0, 0x0},
  {0x513, 0x512, 0x0, 0x0},
  {0x515, 0x514, 0x0, 0x0},
  {0x517, 0x516, 0x0, 0x0},
  {0x519, 0x518, 0x0, 0x0},
  {0x51b, 0x51a, 0x0, 0x0},
  {0x51d, 0x51c, 0x0, 0x0},
  {0x51f, 0x51e, 0x0, 0x0},
  {0x521, 0x520, 0x0, 0x0},
  {0x523, 0x522, 0x0, 0x0},
  {0x525, 0x524, 0x0, 0x0},
  {0x527, 0x526, 0x0, 0x0},
  {0x529, 0x528, 0x0, 0x0},
  {0x52b, 0x52a, 0x0, 0x0},
  {0x52d, 0x52c, 0x0, 0x0},
  {0x52f, 0x52e, 0x0, 0x0},
  {0x561, 0x531, 0x0, 0x0},
  {0x562, 0x532, 0x0, 0x0},
  {0x563, 0x533, 0x0, 0x0},
  {0x564, 0x534, 0x0, 0x0},
  {0x565, 0x535, 0x0, 0x0},
  {0x566, 0x536, 0x0, 0x0},
  {0x567, 0x537, 0x0, 0x0},
  {0x568, 0x538, 0x0, 0x0},
  {0x569, 0x539, 0x0, 0x0},
  {0x56a, 0x53a, 0x0, 0x0},
  {0x56b, 0x53b, 0x0, 0x0},
  {0x56c, 0x53c, 0x0, 0x0},
  {0x56d, 0x53d, 0x0, 0x0},
  {0x56e, 0x53e, 0x0, 0x0},
  {0x56f, 0x53f, 0x0, 0x0},
  {0x570, 0x540, 0x0, 0x0},
  {0x571, 0x541, 0x0, 0x0},
  {0x572, 0x542, 0x0, 0x0},
  {0x573, 0x543, 0x0, 0x0},
  {0x574, 0x544, 0x0, 0x0},
  {0x575, 0x545, 0x0, 0x0},
  {0x576, 0x546, 0x0, 0x0},
  {0x577, 0x547, 0x0, 0x0},
  {0x578, 0x548, 0x0, 0x0},
  {0x579, 0x549, 0x0, 0x0},
  {0x57a, 0x54a, 0x0, 0x0},
  {0x57b, 0x54b, 0x0, 0x0},
  {0x57c, 0x54c, 0x0, 0x0},
  {0x57d, 0x54d, 0x0, 0x0},
  {0x57e, 0x54e, 0x0, 0x0},
  {0x57f, 0x54f, 0x0, 0x0},
  {0x580, 0x550, 0x0, 0x0},
  {0x581, 0x551, 0x0, 0x0},
  {0x582, 0x552, 0x0, 0x0},
  {0x583, 0x553, 0x0, 0x0},
  {0x584, 0x554, 0x0, 0x0},
  {0x585, 0x555, 0x0, 0x0},
  {0x586, 0x556, 0x0, 0x0},
  {0x587, 0x535, 0x552, 0x0},
  {0x10d0, 0x1c90, 0x0, 0x0},
  {0x10d1, 0x1c91, 0x0, 0x0},
  {0x10d2, 0x1c92, 0x0, 0x0},
  {0x10d3, 0x1c93, 0x0, 0x0},
  {0x10d4, 0x1c94, 0x0, 0x0},
  {0x10d5, 0x1c95, 0x0, 0x0},
  {0x10d6, 0x1c96, 0x0, 0x0},
  {0x10d7, 0x1c97, 0x0, 0x0},
  {0x10d8, 0x1c98, 0x0, 0x0},
  {0x10d9, 0x1c99, 0x0, 0x0},
  {0x10da, 0x1c9a, 0x0, 0x0},
  {0x10db, 0x1c9b, 0x0, 0x0},
  {0x10dc, 0x1c9c, 0x0, 0x0},
  {0x10dd, 0x1c9d, 0x0, 0x0},
  {0x10de, 0x1c9e, 0x0, 0x0},
  {0x10df, 0x1c9f, 0x0, 0x0},
  {0x10e0, 0x1ca0, 0x0, 0x0},
  {0x10e1, 0x1ca1, 0x0, 0x0},
  {0x10e2, 0x1ca2, 0x0, 0x0},
  {0x10e3, 0x1ca3, 0x0, 0x0},
  {0x10e4, 0x1ca4, 0x0, 0x0},
  {0x10e5, 0x1ca5, 0x0, 0x0},
  {0x10e6, 0x1ca6, 0x0, 0x0},
  {0x10e7, 0x1ca7, 0x0, 0x0},
  {0x10e8, 0x1ca8, 0x0, 0x0},
  {0x10e9, 0x1ca9, 0x0, 0x0},
  {0x10ea, 0x1caa, 0x0, 0x0},
  {0x10eb, 0x1cab, 0x0, 0x0},
  {0x10ec, 0x1cac, 0x0, 0x0},
  {0x10ed, 0x1cad, 0x0, 0x0},
  {0x10ee, 0x1cae, 0x0, 0x0},
  {0x10ef, 0x1caf, 0x0, 0x0},
  {0x10f0, 0x1cb0, 0x0, 0x0},
  {0x10f1, 0x1cb1, 0x0, 0x0},
  {0x10f2, 0x1cb2, 0x0, 0x0},
  {0x10f3, 0x1cb3, 0x0, 0x0},
  {0x10f4, 0x1cb4, 0x0, 0x0},
  {0x10f5, 0x1cb5, 0x0, 0x0},
  {0x10f6, 0x1cb6, 0x0, 0x0},
  {0x10f7, 0x1cb7, 0x0, 0x0},
  {0x10f8, 0x1cb8, 0x0, 0x0},
  {0x10f9, 0x1cb9, 0x0, 0x0},
  {0x10fa, 0x1cba, 0x0, 0x0},
  {0x10fd, 0x1cbd, 0x0, 0x0},
  {0x10fe, 0x1cbe, 0x0, 0x0},
  {0x10ff, 0x1cbf, 0x0, 0x0},
  {0x13f8, 0x13f0, 0x0, 0x0},
  {0x13f9, 0x13f1, 0x0, 0x0},
  {0x13fa, 0x13f2, 0x0, 0x0},
  {0x13fb, 0x13f3, 0x0, 0x0},
  {0x13fc, 0x13f4, 0x0, 0x0},
  {0x13fd, 0x13f5, 0x0, 0x0},
  {0x1c80, 0x412, 0x0, 0x0},
  {0x1c81, 0x414, 0x0, 0x0},
  {0x1c82, 0x41e, 0x0, 0x0},
  {0x1c83, 0x421, 0x0, 0x0},
  {0x1c84, 0x422, 0x0, 0x0},
  {0x1c85, 0x422, 0x0, 0x0},
  {0x1c86, 0x42a, 0x0, 0x0},
  {0x1c87, 0x462, 0x0, 0x0},
  {0x1c88, 0xa64a, 0x0, 0x0},
  {0x1c8a, 0x1c89, 0x0, 0x0},
  {0x1d79, 0xa77d, 0x0, 0x0},
  {0x1d7d, 0x2c63, 0x0, 0x0},
  {0x1d8e, 0xa7c6, 0x0, 0x0},
  {0x1e01, 0x1e00, 0x0, 0x0},
  {0x1e03, 0x1e02, 0x0, 0x0},
  {0x1e05, 0x1e04, 0x0, 0x0},
  {0x1e07, 0x1e06, 0x0, 0x0},
  {0x1e09, 0x1e08, 0x0, 0x0},
  {0x1e0b, 0x1e0a, 0x0, 0x0},
  {0x1e0d, 0x1e0c, 0x0, 0x0},
  {0x1e0f, 0x1e0e, 0x0, 0x0},
  {0x1e11, 0x1e10, 0x0, 0x0},
  {0x1e13, 0x1e12, 0x0, 0x0},
  {0x1e15, 0x1e14, 0x0, 0x0},
  {0x1e17, 0x1e16, 0x0, 0x0},
  {0x1e19, 0x1e18, 0x0, 0x0},
  {0x1e1b, 0x1e1a, 0x0, 0x0},
  {0x1e1d, 0x1e1c, 0x0, 0x0},
  {0x1e1f, 0x1e1e, 0x0, 0x0},
  {0x1e21, 0x1e20, 0x0, 0x0},
  {0x1e23, 0x1e22, 0x0, 0x0},
  {0x1e25, 0x1e24, 0x0, 0x0},
  {0x1e27, 0x1e26, 0x0, 0x0},
  {0x1e29, 0x1e28, 0x0, 0x0},
  {0x1e2b, 0x1e2a, 0x0, 0x0},
  {0x1e2d, 0x1e2c, 0x0, 0x0},
  {0x1e2f, 0x1e2e, 0x0, 0x0},
  {0x1e31, 0x1e30, 0x0, 0x0},
  {0x1e33, 0x1e32, 0x0, 0x0},
  {0x1e35, 0x1e34, 0x0, 0x0},
  {0x1e37, 0x1e36, 0x0, 0x0},
  {0x1e39, 0x1e38, 0x0, 0x0},
  {0x1e3b, 0x1e3a, 0x0, 0x0},
  {0x1e3d, 0x1e3c, 0x0, 0x0},
  {0x1e3f, 0x1e3e, 0x0, 0x0},
  {0x1e41, 0x1e40, 0x0, 0x0},
  {0x1e43, 0x1e42, 0x0, 0x0},
  {0x1e45, 0x1e44, 0x0, 0x0},
  {0x1e47, 0x1e46, 0x0, 0x0},
  {0x1e49, 0x1e48, 0x0, 0x0},
  {0x1e4b, 0x1e4a, 0x0, 0x0},
  {0x1e4d, 0x1e4c, 0x0, 0x0},
  {0x1e4f, 0x1e4e, 0x0, 0x0},
  {0x1e51, 0x1e50, 0x0, 0x0},
  {0x1e53, 0x1e52, 0x0, 0x0},
  {0x1e55, 0x1e54, 0x0, 0x0},
  {0x1e57, 0x1e56, 0x0, 0x0},
  {0x1e59, 0x1e58, 0x0, 0x0},
  {0x1e5b, 0x1e5a, 0x0, 0x0},
  {0x1e5d, 0x1e5c, 0x0, 0x0},
  {0x1e5f, 0x1e5e, 0x0, 0x0},
  {0x1e61, 0x1e60, 0x0, 0x0},
  {0x1e63, 0x1e62, 0x0, 0x0},
  {0x1e65, 0x1e64, 0x0, 0x0},
  {0x1e67, 0x1e66, 0x0, 0x0},
  {0x1e69, 0x1e68, 0x0, 0x0},
  {0x1e6b, 0x1e6a, 0x0, 0x0},
  {0x1e6d, 0x1e6c, 0x0, 0x0},
  {0x1e6f, 0x1e6e, 0x0, 0x0},
  {0x1e71, 0x1e70, 0x0, 0x0},
  {0x1e73, 0x1e72, 0x0, 0x0},
  {0x1e75, 0x1e74, 0x0, 0x0},
  {0x1e77, 0x1e76, 0x0, 0x0},
  {0x1e79, 0x1e78, 0x0, 0x0},
  {0x1e7b, 0x1e7a, 0x0, 0x0},
  {0x1e7d, 0x1e7c, 0x0, 0x0},
  {0x1e7f, 0x1e7e, 0x0, 0x0},
  {0x1e81, 0x1e80, 0x0, 0x0},
  {0x1e83, 0x1e82, 0x0, 0x0},
  {0x1e85, 0x1e84, 0x0, 0x0},
  {0x1e87, 0x1e86, 0x0, 0x0},
  {0x1e89, 0x1e88, 0x0, 0x0},
  {0x1e8b, 0x1e8a, 0x0, 0x0},
  {0x1e8d, 0x1e8c, 0x0, 0x0},
  {0x1e8f, 0x1e8e, 0x0, 0x0},
  {0x1e91, 0x1e90, 0x0, 0x0},
  {0x1e93, 0x1e92, 0x0, 0x0},
  {0x1e95, 0x1e94, 0x0, 0x0},
  {0x1e96, 0x48, 0x331, 0x0},
  {0x1e97, 0x54, 0x308, 0x0},
  {0x1e98, 0x57, 0x30a, 0x0},
  {0x1e99, 0x59, 0x30a, 0x0},
  {0x1e9a, 0x41, 0x2be, 0x0},
  {0x1e9b, 0x1e60, 0x0, 0x0},
  {0x1ea1, 0x1ea0, 0x0, 0x0},
  {0x1ea3, 0x1ea2, 0x0, 0x0},
  {0x1ea5, 0x1ea4, 0x0, 0x0},
  {0x1ea7, 0x1ea6, 0x0, 0x0},
  {0x1ea9, 0x1ea8, 0x0, 0x0},
  {0x1eab, 0x1eaa, 0x0, 0x0},
  {0x1ead, 0x1eac, 0x0, 0x0},
  {0x1eaf, 0x1eae, 0x0, 0x0},
  {0x1eb1, 0x1eb0, 0x0, 0x0},
  {0x1eb3, 0x1eb2, 0x0, 0x0},
  {0x1eb5, 0x1eb4, 0x0, 0x0},
  {0x1eb7, 0x1eb6, 0x0, 0x0},
  {0x1eb9, 0x1eb8, 0x0, 0x0},
  {0x1ebb, 0x1eba, 0x0, 0x0},
  {0x1ebd, 0x1ebc, 0x0, 0x0},
  {0x1ebf, 0x1ebe, 0x0, 0x0},
  {0x1ec1, 0x1ec0, 0x0, 0x0},
  {0x1ec3, 0x1ec2, 0x0, 0x0},
  {0x1ec5, 0x1ec4, 0x0, 0x0},
  {0x1ec7, 0x1ec6, 0x0, 0x0},
  {0x1ec9, 0x1ec8, 0x0, 0x0},
  {0x1ecb, 0x1eca, 0x0, 0x0},
  {0x1ecd, 0x1ecc, 0x0, 0x0},
  {0x1ecf, 0x1ece, 0x0, 0x0},
  {0x1ed1, 0x1ed0, 0x0, 0x0},
  {0x1ed3, 0x1ed2, 0x0, 0x0},
  {0x1ed5, 0x1ed4, 0x0, 0x0},
  {0x1ed7, 0x1ed6, 0x0, 0x0},
  {0x1ed9, 0x1ed8, 0x0, 0x0},
  {0x1edb, 0x1eda, 0x0, 0x0},
  {0x1edd, 0x1edc, 0x0, 0x0},
  {0x1edf, 0x1ede, 0x0, 0x0},
  {0x1ee1, 0x1ee0, 0x0, 0x0},
  {0x1ee3, 0x1ee2, 0x0, 0x0},
  {0x1ee5, 0x1ee4, 0x0, 0x0},
  {0x1ee7, 0x1ee6, 0x0, 0x0},
  {0x1ee9, 0x1ee8, 0x0, 0x0},
  {0x1eeb, 0x1eea, 0x0, 0x0},
  {0x1eed, 0x1eec, 0x0, 0x0},
  {0x1eef, 0x1eee, 0x0, 0x0},
  {0x1ef1, 0x1ef0, 0x0, 0x0},
  {0x1ef3, 0x1ef2, 0x0, 0x0},
  {0x1ef5, 0x1ef4, 0x0, 0x0},
  {0x1ef7, 0x1ef6, 0x0, 0x0},
  {0x1ef9, 0x1ef8, 0x0, 0x0},
  {0x1efb, 0x1efa, 0x0, 0x0},
  {0x1efd, 0x1efc, 0x0, 0x0},
  {0x1eff, 0x1efe, 0x0, 0x0},
  {0x1f00, 0x1f08, 0x0, 0x0},
  {0x1f01, 0x1f09, 0x0, 0x0},
  {0x1f02, 0x1f0a, 0x0, 0x0},
  {0x1f03, 0x1f0b, 0x0, 0x0},
  {0x1f04, 0x1f0c, 0x0, 0x0},
  {0x1f05, 0x1f0d, 0x0, 0x0},
  {0x1f06, 0x1f0e, 0x0, 0x0},
  {0x1f07, 0x1f0f, 0x0, 0x0},
  {0x1f10, 0x1f18, 0x0, 0x0},
  {0x1f11, 0x1f19, 0x0, 0x0},
  {0x1f12, 0x1f1a, 0x0, 0x0},
  {0x1f13, 0x1f1b, 0x0, 0x0},
  {0x1f14, 0x1f1c, 0x0, 0x0},
  {0x1f15, 0x1f1d, 0x0, 0x0},
  {0x1f20, 0x1f28, 0x0, 0x0},
  {0x1f21, 0x1f29, 0x0, 0x0},
  {0x1f22, 0x1f2a, 0x0, 0x0},
  {0x1f23, 0x1f2b, 0x0, 0x0},
  {0x1f24, 0x1f2c, 0x0, 0x0},
  {0x1f25, 0x1f2d, 0x0, 0x0},
  {0x1f26, 0x1f2e, 0x0, 0x0},
  {0x1f27, 0x1f2f, 0x0, 0x0},
  {0x1f30, 0x1f38, 0x0, 0x0},
  {0x1f31, 0x1f39, 0x0, 0x0},
  {0x1f32, 0x1f3a, 0x0, 0x0},
  {0x1f33, 0x1f3b, 0x0, 0x0},
  {0x1f34, 0x1f3c, 0x0, 0x0},
  {0x1f35, 0x1f3d, 0x0, 0x0},
  {0x1f36, 0x1f3e, 0x0, 0x0},
  {0x1f37, 0x1f3f, 0x0, 0x0},
  {0x1f40, 0x1f48, 0x0, 0x0},
  {0x1f41, 0x1f49, 0x0, 0x0},
  {0x1f42, 0x1f4a, 0x0, 0x0},
  {0x1f43, 0x1f4b, 0x0, 0x0},
  {0x1f44, 0x1f4c, 0x0, 0x0},
  {0x1f45, 0x1f4d, 0x0, 0x0},
  {0x1f50, 0x3a5, 0x313, 0x0},
  {0x1f51, 0x1f59, 0x0, 0x0},
  {0x1f52, 0x3a5, 0x313, 0x300},
  {0x1f53, 0x1f5b, 0x0, 0x0},
  {0x1f54, 0x3a5, 0x313, 0x301},
  {0x1f55, 0x1f5d, 0x0, 0x0},
  {0x1f56, 0x3a5, 0x313, 0x342},
  {0x1f57, 0x1f5f, 0x0, 0x0},
  {0x1f60, 0x1f68, 0x0, 0x0},
  {0x1f61, 0x1f69, 0x0, 0x0},
  {0x1f62, 0x1f6a, 0x0, 0x0},
  {0x1f63, 0x1f6b, 0x0, 0x0},
  {0x1f64, 0x1f6c, 0x0, 0x0},
  {0x1f65, 0x1f6d, 0x0, 0x0},
  {0x1f66, 0x1f6e, 0x0, 0x0},
  {0x1f67, 0x1f6f, 0x0, 0x0},
  {0x1f70, 0x1fba, 0x0, 0x0},
  {0x1f71, 0x1fbb, 0x0, 0x0},
  {0x1f72, 0x1fc8, 0x0, 0x0},
  {0x1f73, 0x1fc9, 0x0, 0x0},
  {0x1f74, 0x1fca, 0x0, 0x0},
  {0x1f75, 0x1fcb, 0x0, 0x0},
  {0x1f76, 0x1fda, 0x0, 0x0},
  {0x1f77, 0x1fdb, 0x0, 0x0},
  {0x1f78, 0x1ff8, 0x0, 0x0},
  {0x1f79, 0x1ff9, 0x0, 0x0},
  {0x1f7a, 0x1fea, 0x0, 0x0},
  {0x1f7b, 0x1feb, 0x0, 0x0},
  {0x1f7c, 0x1ffa, 0x0, 0x0},
  {0x1f7d, 0x1ffb, 0x0, 0x0},
  {0x1f80, 0x1f08, 0x399, 0x0},
  {0x1f81, 0x1f09, 0x399, 0x0},
  {0x1f82, 0x1f0a, 0x399, 0x0},
  {0x1f83, 0x1f0b, 0x399, 0x0},
  {0x1f84, 0x1f0c, 0x399, 0x0},
  {0x1f85, 0x1f0d, 0x399, 0x0},
  {0x1f86, 0x1f0e, 0x399, 0x0},
  {0x1f87, 0x1f0f, 0x399, 0x0},
  {0x1f88, 0x1f08, 0x399, 0x0},
  {0x1f89, 0x1f09, 0x399, 0x0},
  {0x1f8a, 0x1f0a, 0x399, 0x0},
  {0x1f8b, 0x1f0b, 0x399, 0x0},
  {0x1f8c, 0x1f0c, 0x399, 0x0},
  {0x1f8d, 0x1f0d, 0x399, 0x0},
  {0x1f8e, 0x1f0e, 0x399, 0x0},
  {0x1f8f, 0x1f0f, 0x399, 0x0},
  {0x1f90, 0x1f28, 0x399, 0x0},
  {0x1f91, 0x1f29, 0x399, 0x0},
  {0x1f92, 0x1f2a, 0x399, 0x0},
  {0x1f93, 0x1f2b, 0x399, 0x0},
  {0x1f94, 0x1f2c, 0x399, 0x0},
  {0x1f95, 0x1f2d, 0x399, 0x0},
  {0x1f96, 0x1f2e, 0x399, 0x0},
  {0x1f97, 0x1f2f, 0x399, 0x0},
  {0x1f98, 0x1f28, 0x399, 0x0},
  {0x1f99, 0x1f29, 0x399, 0x0},
  {0x1f9a, 0x1f2a, 0x399, 0x0},
  {0x1f9b, 0x1f2b, 0x399, 0x0},
  {0x1f9c, 0x1f2c, 0x399, 0x0},
  {0x1f9d, 0x1f2d, 0x399, 0x0},
  {0x1f9e, 0x1f2e, 0x399, 0x0},
  {0x1f9f, 0x1f2f, 0x399, 0x0},
  {0x1fa0, 0x1f68, 0x399, 0x0},
  {0x1fa1, 0x1f69, 0x399, 0x0},
  {0x1fa2, 0x1f6a, 0x399, 0x0},
  {0x1fa3, 0x1f6b, 0x399, 0x0},
  {0x1fa4, 0x1f6c, 0x399, 0x0},
  {0x1fa5, 0x1f6d, 0x399, 0x0},
  {0x1fa6, 0x1f6e, 0x399, 0x0},
  {0x1fa7, 0x1f6f, 0x399, 0x0},
  {0x1fa8, 0x1f68, 0x399, 0x0},
  {0x1fa9, 0x1f69, 0x399, 0x0},
  {0x1faa, 0x1f6a, 0x399, 0x0},
  {0x1fab, 0x1f6b, 0x399, 0x0},
  {0x1fac, 0x1f6c, 0x399, 0x0},
  {0x1fad, 0x1f6d, 0x399, 0x0},
  {0x1fae, 0x1f6e, 0x399, 0x0},
  {0x1faf, 0x1f6f, 0x399, 0x0},
  {0x1fb0, 0x1fb8, 0x0, 0x0},
  {0x1fb1, 0x1fb9, 0x0, 0x0},
  {0x1fb2, 0x1fba, 0x399, 0x0},
  {0x1fb3, 0x391, 0x399, 0x0},
  {0x1fb4, 0x386, 0x399, 0x0},
  {0x1fb6, 0x391, 0x342, 0x0},
  {0x1fb7, 0x391, 0x342, 0x399},
  {0x1fbc, 0x391, 0x399, 0x0},
  {0x1fbe, 0x399, 0x0, 0x0},
  {0x1fc2, 0x1fca, 0x399, 0x0},
  {0x1fc3, 0x397, 0x399, 0x0},
  {0x1fc4, 0x389, 0x399, 0x0},
  {0x1fc6, 0x397, 0x342, 0x0},
  {0x1fc7, 0x397, 0x342, 0x399},
  {0x1fcc, 0x397, 0x399, 0x0},
  {0x1fd0, 0x1fd8, 0x0, 0x0},
  {0x1fd1, 0x1fd9, 0x0, 0x0},
  {0x1fd2, 0x399, 0x308, 0x300},
  {0x1fd3, 0x399, 0x308, 0x301},
  {0x1fd6, 0x399, 0x342, 0x0},
  {0x1fd7, 0x399, 0x308, 0x342},
  {0x1fe0, 0x1fe8, 0x0, 0x0},
  {0x1fe1, 0x1fe9, 0x0, 0x0},
  {0x1fe2, 0x3a5, 0x308, 0x300},
  {0x1fe3, 0x3a5, 0x308, 0x301},
  {0x1fe4, 0x3a1, 0x313, 0x0},
  {0x1fe5, 0x1fec, 0x0, 0x0},
  {0x1fe6, 0x3a5, 0x342, 0x0},
  {0x1fe7, 0x3a5, 0x308, 0x342},
  {0x1ff2, 0x1ffa, 0x399, 0x0},
  {0x1ff3, 0x3a9, 0x399, 0x0},
  {0x1ff4, 0x38f, 0x399, 0x0},
  {0x1ff6, 0x3a9, 0x342, 0x0},
  {0x1ff7, 0x3a9, 0x342, 0x399},
  {0x1ffc, 0x3a9, 0x399, 0x0},
  {0x214e, 0x2132, 0x0, 0x0},
  {0x2170, 0x2160, 0x0, 0x0},
  {0x2171, 0x2161, 0x0, 0x0},
  {0x2172, 0x2162, 0x0, 0x0},
  {0x2173, 0x2163, 0x0, 0x0},
  {0x2174, 0x2164, 0x0, 0x0},
  {0x2175, 0x2165, 0x0, 0x0},
  {0x2176, 0x2166, 0x0, 0x0},
  {0x2177, 0x2167, 0x0, 0x0},
  {0x2178, 0x2168, 0x0, 0x0},
  {0x2179, 0x2169, 0x0, 0x0},
  {0x217a, 0x216a, 0x0, 0x0},
  {0x217b, 0x216b, 0x0, 0x0},
  {0x217c, 0x216c, 0x0, 0x0},
  {0x217d, 0x216d, 0x0, 0x0},
  {0x217e, 0x216e, 0x0, 0x0},
  {0x217f, 0x216f, 0x0, 0x0},
  {0x2184, 0x2183, 0x0, 0x0},
  {0x24d0, 0x24b6, 0x0, 0x0},
  {0x24d1, 0x24b7, 0x0, 0x0},
  {0x24d2, 0x24b8, 0x0, 0x0},
  {0x24d3, 0x24b9, 0x0, 0x0},
  {0x24d4, 0x24ba, 0x0, 0x0},
  {0x24d5, 0x24bb, 0x0, 0x0},
  {0x24d6, 0x24bc, 0x0, 0x0},
  {0x24d7, 0x24bd, 0x0, 0x0},
  {0x24d8, 0x24be, 0x0, 0x0},
  {0x24d9, 0x24bf, 0x0, 0x0},
  {0x24da, 0x24c0, 0x0, 0x0},
  {0x24db, 0x24c1, 0x0, 0x0},
  {0x24dc, 0x24c2, 0x0, 0x0},
  {0x24dd, 0x24c3, 0x0, 0x0},
  {0x24de, 0x24c4, 0x0, 0x0},
  {0x24df, 0x24c5, 0x0, 0x0},
  {0x24e0, 0x24c6, 0x0, 0x0},
  {0x24e1, 0x24c7, 0x0, 0x0},
  {0x24e2, 0x24c8, 0x0, 0x0},
  {0x24e3, 0x24c9, 0x0, 0x0},
  {0x24e4, 0x24ca, 0x0, 0x0},
  {0x24e5, 0x24cb, 0x0, 0x0},
  {0x24e6, 0x24cc, 0x0, 0x0},
  {0x24e7, 0x24cd, 0x0, 0x0},
  {0x24e8, 0x24ce, 0x0, 0x0},
  {0x24e9, 0x24cf, 0x0, 0x0},
  {0x2c30, 0x2c00, 0x0, 0x0},
  {0x2c31, 0x2c01, 0x0, 0x0},
  {0x2c32, 0x2c02, 0x0, 0x0},
  {0x2c33, 0x2c03, 0x0, 0x0},
  {0x2c34, 0x2c04, 0x0, 0x0},
  {0x2c35, 0x2c05, 0x0, 0x0},
  {0x2c36, 0x2c06, 0x0, 0x0},
  {0x2c37, 0x2c07, 0x0, 0x0},
  {0x2c38, 0x2c08, 0x0, 0x0},
  {0x2c39, 0x2c09, 0x0, 0x0},
  {0x2c3a, 0x2c0a, 0x0, 0x0},
  {0x2c3b, 0x2c0b, 0x0, 0x0},
  {0x2c3c, 0x2c0c, 0x0, 0x0},
  {0x2c3d, 0x2c0d, 0x0, 0x0},
  {0x2c3e, 0x2c0e, 0x0, 0x0},
  {0x2c3f, 0x2c0f, 0x0, 0x0},
  {0x2c40, 0x2c10, 0x0, 0x0},
  {0x2c41, 0x2c11, 0x0, 0x0},
  {0x2c42, 0x2c12, 0x0, 0x0},
  {0x2c43, 0x2c13, 0x0, 0x0},
  {0x2c44, 0x2c14, 0x0, 0x0},
  {0x2c45, 0x2c15, 0x0, 0x0},
  {0x2c46, 0x2c16, 0x0, 0x0},
  {0x2c47, 0x2c17, 0x0, 0x0},
  {0x2c48, 0x2c18, 0x0, 0x0},
  {0x2c49, 0x2c19, 0x0, 0x0},
  {0x2c4a, 0x2c1a, 0x0, 0x0},
  {0x2c4b, 0x2c1b, 0x0, 0x0},
  {0x2c4c, 0x2c1c, 0x0, 0x0},
  {0x2c4d, 0x2c1d, 0x0, 0x0},
  {0x2c4e, 0x2c1e, 0x0, 0x0},
  {0x2c4f, 0x2c1f, 0x0, 0x0},
  {0x2c50, 0x2c20, 0x0, 0x0},
  {0x2c51, 0x2c21, 0x0, 0x0},
  {0x2c52, 0x2c22, 0x0, 0x0},
  {0x2c53, 0x2c23, 0x0, 0x0},
  {0x2c54, 0x2c24, 0x0, 0x0},
  {0x2c55, 0x2c25, 0x0, 0x0},
  {0x2c56, 0x2c26, 0x0, 0x0},
  {0x2c57, 0x2c27, 0x0, 0x0},
  {0x2c58, 0x2c28, 0x0, 0x0},
  {0x2c59, 0x2c29, 0x0, 0x0},
  {0x2c5a, 0x2c2a, 0x0, 0x0},
  {0x2c5b, 0x2c2b, 0x0, 0x0},
  {0x2c5c, 0x2c2c, 0x0, 0x0},
  {0x2c5d, 0x2c2d, 0x0, 0x0},
  {0x2c5e, 0x2c2e, 0x0, 0x0},
  {0x2c5f, 0x2c2f, 0x0, 0x0},
  {0x2c61, 0x2c60, 0x0, 0x0},
  {0x2c65, 0x23a, 0x0, 0x0},
  {0x2c66, 0x23e, 0x0, 0x0},
  {0x2c68, 0x2c67, 0x0, 0x0},
  {0x2c6a, 0x2c69, 0x0, 0x0},
  {0x2c6c, 0x2c6b, 0x0, 0x0},
  {0x2c73, 0x2c72, 0x0, 0x0},
  {0x2c76, 0x2c75, 0x0, 0x0},
  {0x2c81, 0x2c80, 0x0, 0x0},
  {0x2c83, 0x2c82, 0x0, 0x0},
  {0x2c85, 0x2c84, 0x0, 0x0},
  {0x2c87, 0x2c86, 0x0, 0x0},
  {0x2c89, 0x2c88, 0x0, 0x0},
  {0x2c8b, 0x2c8a, 0x0, 0x0},
  {0x2c8d, 0x2c8c, 0x0, 0x0},
  {0x2c8f, 0x2c8e, 0x0, 0x0},
  {0x2c91, 0x2c90, 0x0, 0x0},
  {0x2c93, 0x2c92, 0x0, 0x0},
  {0x2c95, 0x2c94, 0x0, 0x0},
  {0x2c97, 0x2c96, 0x0, 0x0},
  {0x2c99, 0x2c98, 0x0, 0x0},
  {0x2c9b, 0x2c9a, 0x0, 0x0},
  {0x2c9d, 0x2c9c, 0x0, 0x0},
  {0x2c9f, 0x2c9e, 0x0, 0x0},
  {0x2ca1, 0x2ca0, 0x0, 0x0},
  {0x2ca3, 0x2ca2, 0x0, 0x0},
  {0x2ca5, 0x2ca4, 0x0, 0x0},
  {0x2ca7, 0x2ca6, 0x0, 0x0},
  {0x2ca9, 0x2ca8, 0x0, 0x0},
  {0x2cab, 0x2caa, 0x0, 0x0},
  {0x2cad, 0x2cac, 0x0, 0x0},
  {0x2caf, 0x2cae, 0x0, 0x0},
  {0x2cb1, 0x2cb0, 0x0, 0x0},
  {0x2cb3, 0x2cb2, 0x0, 0x0},
  {0x2cb5, 0x2cb4, 0x0, 0x0},
  {0x2cb7, 0x2cb6, 0x0, 0x0},
  {0x2cb9, 0x2cb8, 0x0, 0x0},
  {0x2cbb, 0x2cba, 0x0, 0x0},
  {0x2cbd, 0x2cbc, 0x0, 0x0},
  {0x2cbf, 0x2cbe, 0x0, 0x0},
  {0x2cc1, 0x2cc0, 0x0, 0x0},
  {0x2cc3, 0x2cc2, 0x0, 0x0},
  {0x2cc5, 0x2cc4, 0x0, 0x0},
  {0x2cc7, 0x2cc6, 0x0, 0x0},
  {0x2cc9, 0x2cc8, 0x0, 0x0},
  {0x2ccb, 0x2cca, 0x0, 0x0},
  {0x2ccd, 0x2ccc, 0x0, 0x0},
  {0x2ccf, 0x2cce, 0x0, 0x0},
  {0x2cd1, 0x2cd0, 0x0, 0x0},
  {0x2cd3, 0x2cd2, 0x0, 0x0},
  {0x2cd5, 0x2cd4, 0x0, 0x0},
  {0x2cd7, 0x2cd6, 0x0, 0x0},
  {0x2cd9, 0x2cd8, 0x0, 0x0},
  {0x2cdb, 0x2cda, 0x0, 0x0},
  {0x2cdd, 0x2cdc, 0x0, 0x0},
  {0x2cdf, 0x2cde, 0x0, 0x0},
  {0x2ce1, 0x2ce0, 0x0, 0x0},
  {0x2ce3, 0x2ce2, 0x0, 0x0},
  {0x2cec, 0x2ceb, 0x0, 0x0},
  {0x2cee, 0x2ced, 0x0, 0x0},
  {0x2cf3, 0x2cf2, 0x0, 0x0},
  {0x2d00, 0x10a0, 0x0, 0x0},
  {0x2d01, 0x10a1, 0x0, 0x0},
  {0x2d02, 0x10a2, 0x0, 0x0},
  {0x2d03, 0x10a3, 0x0, 0x0},
  {0x2d04, 0x10a4, 0x0, 0x0},
  {0x2d05, 0x10a5, 0x0, 0x0},
  {0x2d06, 0x10a6, 0x0, 0x0},
  {0x2d07, 0x10a7, 0x0, 0x0},
  {0x2d08, 0x10a8, 0x0, 0x0},
  {0x2d09, 0x10a9, 0x0, 0x0},
  {0x2d0a, 0x10aa, 0x0, 0x0},
  {0x2d0b, 0x10ab, 0x0, 0x0},
  {0x2d0c, 0x10ac, 0x0, 0x0},
  {0x2d0d, 0x10ad, 0x0, 0x0},
  {0x2d0e, 0x10ae, 0x0, 0x0},
  {0x2d0f, 0x10af, 0x0, 0x0},
  {0x2d10, 0x10b0, 0x0, 0x0},
  {0x2d11, 0x10b1, 0x0, 0x0},
  {0x2d12, 0x10b2, 0x0, 0x0},
  {0x2d13, 0x10b3, 0x0, 0x0},
  {0x2d14, 0x10b4, 0x0, 0x0},
  {0x2d15, 0x10b5, 0x0, 0x0},
  {0x2d16, 0x10b6, 0x0, 0x0},
  {0x2d17, 0x10b7, 0x0, 0x0},
  {0x2d18, 0x10b8, 0x0, 0x0},
  {0x2d19, 0x10b9, 0x0, 0x0},
  {0x2d1a, 0x10ba, 0x0, 0x0},
  {0x2d1b, 0x10bb, 0x0, 0x0},
  {0x2d1c, 0x10bc, 0x0, 0x0},
  {0x2d1d, 0x10bd, 0x0, 0x0},
  {0x2d1e, 0x10be, 0x0, 0x0},
  {0x2d1f, 0x10bf, 0x0, 0x0},
  {0x2d20, 0x10c0, 0x0, 0x0},
  {0x2d21, 0x10c1, 0x0, 0x0},
  {0x2d22, 0x10c2, 0x0, 0x0},
  {0x2d23, 0x10c3, 0x0, 0x0},
  {0x2d24, 0x10c4, 0x0, 0x0},
  {0x2d25, 0x10c5, 0x0, 0x0},
  {0x2d27, 0x10c7, 0x0, 0x0},
  {0x2d2d, 0x10cd, 0x0, 0x0},
  {0xa641, 0xa640, 0x0, 0x0},
  {0xa643, 0xa642, 0x0, 0x0},
  {0xa645, 0xa644, 0x0, 0x0},
  {0xa647, 0xa646, 0x0, 0x0},
  {0xa649, 0xa648, 0x0, 0x0},
  {0xa64b, 0xa64a, 0x0, 0x0},
  {0xa64d, 0xa64c, 0x0, 0x0},
  {0xa64f, 0xa64e, 0x0, 0x0},
  {0xa651, 0xa650, 0x0, 0x0},
  {0xa653, 0xa652, 0x0, 0x0},
  {0xa655, 0xa654, 0x0, 0x0},
  {0xa657, 0xa656, 0x0, 0x0},
  {0xa659, 0xa658, 0x0, 0x0},
  {0xa65b, 0xa65a, 0x0, 0x0},
  {0xa65d, 0xa65c, 0x0, 0x0},
  {0xa65f, 0xa65e, 0x0, 0x0},
  {0xa661, 0xa660, 0x0, 0x0},
  {0xa663, 0xa662, 0x0, 0x0},
  {0xa665, 0xa664, 0x0, 0x0},
  {0xa667, 0xa666, 0x0, 0x0},
  {0xa669, 0xa668, 0x0, 0x0},
  {0xa66b, 0xa66a, 0x0, 0x0},
  {0xa66d, 0xa66c, 0x0, 0x0},
  {0xa681, 0xa680, 0x0, 0x0},
  {0xa683, 0xa682, 0x0, 0x0},
  {0xa685, 0xa684, 0x0, 0x0},
  {0xa687, 0xa686, 0x0, 0x0},
  {0xa689, 0xa688, 0x0, 0x0},
  {0xa68b, 0xa68a, 0x0, 0x0},
  {0xa68d, 0xa68c, 0x0, 0x0},
  {0xa68f, 0xa68e, 0x0, 0x0},
  {0xa691, 0xa690, 0x0, 0x0},
  {0xa693, 0xa692, 0x0, 0x0},
  {0xa695, 0xa694, 0x0, 0x0},
  {0xa697, 0xa696, 0x0, 0x0},
  {0xa699, 0xa698, 0x0, 0x0},
  {0xa69b, 0xa69a, 0x0, 0x0},
  {0xa723, 0xa722, 0x0, 0x0},
  {0xa725, 0xa724, 0x0, 0x0},
  {0xa727, 0xa726, 0x0, 0x0},
  {0xa729, 0xa728, 0x0, 0x0},
  {0xa72b, 0xa72a, 0x0, 0x0},
  {0xa72d, 0xa72c, 0x0, 0x0},
  {0xa72f, 0xa72e, 0x0, 0x0},
  {0xa733, 0xa732, 0x0, 0x0},
  {0xa735, 0xa734, 0x0, 0x0},
  {0xa737, 0xa736, 0x0, 0x0},
  {0xa739, 0xa738, 0x0, 0x0},
  {0xa73b, 0xa73a, 0x0, 0x0},
  {0xa73d, 0xa73c, 0x0, 0x0},
  {0xa73f, 0xa73e, 0x0, 0x0},
  {0xa741, 0xa740, 0x0, 0x0},
  {0xa743, 0xa742, 0x0, 0x0},
  {0xa745, 0xa744, 0x0, 0x0},
  {0xa747, 0xa746, 0x0, 0x0},
  {0xa749, 0xa748, 0x0, 0x0},
  {0xa74b, 0xa74a, 0x0, 0x0},
  {0xa74d, 0xa74c, 0x0, 0x0},
  {0xa74f, 0xa74e, 0x0, 0x0},
  {0xa751, 0xa750, 0x0, 0x0},
  {0xa753, 0xa752, 0x0, 0x0},
  {0xa755, 0xa754, 0x0, 0x0},
  {0xa757, 0xa756, 0x0, 0x0},
  {0xa759, 0xa758, 0x0, 0x0},
  {0xa75b, 0xa75a, 0x0, 0x0},
  {0xa75d, 0xa75c, 0x0, 0x0},
  {0xa75f, 0xa75e, 0x0, 0x0},
  {0xa761, 0xa760, 0x0, 0x0},
  {0xa763, 0xa762, 0x0, 0x0},
  {0xa765, 0xa764, 0x0, 0x0},
  {0xa767, 0xa766, 0x0, 0x0},
  {0xa769, 0xa768, 0x0, 0x0},
  {0xa76b, 0xa76a, 0x0, 0x0},
  {0xa76d, 0xa76c, 0x0, 0x0},
  {0xa76f, 0xa76e, 0x0, 0x0},
  {0xa77a, 0xa779, 0x0, 0x0},
  {0xa77c, 0xa77b, 0x0, 0x0},
  {0xa77f, 0xa77e, 0x0, 0x0},
  {0xa781, 0xa780, 0x0, 0x0},
  {0xa783, 0xa782, 0x0, 0x0},
  {0xa785, 0xa784, 0x0, 0x0},
  {0xa787, 0xa786, 0x0, 0x0},
  {0xa78c, 0xa78b, 0x0, 0x0},
  {0xa791, 0xa790, 0x0, 0x0},
  {0xa793, 0xa792, 0x0, 0x0},
  {0xa794, 0xa7c4, 0x0, 0x0},
  {0xa797, 0xa796, 0x0, 0x0},
  {0xa799, 0xa798, 0x0, 0x0},
  {0xa79b, 0xa79a, 0x0, 0x0},
  {0xa79d, 0xa79c, 0x0, 0x0},
  {0xa79f, 0xa79e, 0x0, 0x0},
  {0xa7a1, 0xa7a0, 0x0, 0x0},
  {0xa7a3, 0xa7a2, 0x0, 0x0},
  {0xa7a5, 0xa7a4, 0x0, 0x0},
  {0xa7a7, 0xa7a6, 0x0, 0x0},
  {0xa7a9, 0xa7a8, 0x0, 0x0},
  {0xa7b5, 0xa7b4, 0x0, 0x0},
  {0xa7b7, 0xa7b6, 0x0, 0x0},
  {0xa7b9, 0xa7b8, 0x0, 0x0},
  {0xa7bb, 0xa7ba, 0x0, 0x0},
  {0xa7bd, 0xa7bc, 0x0, 0x0},
  {0xa7bf, 0xa7be, 0x0, 0x0},
  {0xa7c1, 0xa7c0, 0x0, 0x0},
  {0xa7c3, 0xa7c2, 0x0, 0x0},
  {0xa7c8, 0xa7c7, 0x0, 0x0},
  {0xa7ca, 0xa7c9, 0x0, 0x0},
  {0xa7cd, 0xa7cc, 0x0, 0x0},
  {0xa7cf, 0xa7ce, 0x0, 0x0},
  {0xa7d1, 0xa7d0, 0x0, 0x0},
  {0xa7d3, 0xa7d2, 0x0, 0x0},
  {0xa7d5, 0xa7d4, 0x0, 0x0},
  {0xa7d7, 0xa7d6, 0x0, 0x0},
  {0xa7d9, 0xa7d8, 0x0, 0x0},
  {0xa7db, 0xa7da, 0x0, 0x0},
  {0xa7f6, 0xa7f5, 0x0, 0x0},
  {0xab53, 0xa7b3, 0x0, 0x0},
  {0xab70, 0x13a0, 0x0, 0x0},
  {0xab71, 0x13a1, 0x0, 0x0},
  {0xab72, 0x13a2, 0x0, 0x0},
  {0xab73, 0x13a3, 0x0, 0x0},
  {0xab74, 0x13a4, 0x0, 0x0},
  {0xab75, 0x13a5, 0x0, 0x0},
  {0xab76, 0x13a6, 0x0, 0x0},
  {0xab77, 0x13a7, 0x0, 0x0},
  {0xab78, 0x13a8, 0x0, 0x0},
  {0xab79, 0x13a9, 0x0, 0x0},
  {0xab7a, 0x13aa, 0x0, 0x0},
  {0xab7b, 0x13ab, 0x0, 0x0},
  {0xab7c, 0x13ac, 0x0, 0x0},
  {0xab7d, 0x13ad, 0x0, 0x0},
  {0xab7e, 0x13ae, 0x0, 0x0},
  {0xab7f, 0x13af, 0x0, 0x0},
  {0xab80, 0x13b0, 0x0, 0x0},
  {0xab81, 0x13b1, 0x0, 0x0},
  {0xab82, 0x13b2, 0x0, 0x0},
  {0xab83, 0x13b3, 0x0, 0x0},
  {0xab84, 0x13b4, 0x0, 0x0},
  {0xab85, 0x13b5, 0x0, 0x0},
  {0xab86, 0x13b6, 0x0, 0x0},
  {0xab87, 0x13b7, 0x0, 0x0},
  {0xab88, 0x13b8, 0x0, 0x0},
  {0xab89, 0x13b9, 0x0, 0x0},
  {0xab8a, 0x13ba, 0x0, 0x0},
  {0xab8b, 0x13bb, 0x0, 0x0},
  {0xab8c, 0x13bc, 0x0, 0x0},
  {0xab8d, 0x13bd, 0x0, 0x0},
  {0xab8e, 0x13be, 0x0, 0x0},
  {0xab8f, 0x13bf, 0x0, 0x0},
  {0xab90, 0x13c0, 0x0, 0x0},
  {0xab91, 0x13c1, 0x0, 0x0},
  {0xab92, 0x13c2, 0x0, 0x0},
  {0xab93, 0x13c3, 0x0, 0x0},
  {0xab94, 0x13c4, 0x0, 0x0},
  {0xab95, 0x13c5, 0x0, 0x0},
  {0xab96, 0x13c6, 0x0, 0x0},
  {0xab97, 0x13c7, 0x0, 0x0},
  {0xab98, 0x13c8, 0x0, 0x0},
  {0xab99, 0x13c9, 0x0, 0x0},
  {0xab9a, 0x13ca, 0x0, 0x0},
  {0xab9b, 0x13cb, 0x0, 0x0},
  {0xab9c, 0x13cc, 0x0, 0x0},
  {0xab9d, 0x13cd, 0x0, 0x0},
  {0xab9e, 0x13ce, 0x0, 0x0},
  {0xab9f, 0x13cf, 0x0, 0x0},
  {0xaba0, 0x13d0, 0x0, 0x0},
  {0xaba1, 0x13d1, 0x0, 0x0},
  {0xaba2, 0x13d2, 0x0, 0x0},
  {0xaba3, 0x13d3, 0x0, 0x0},
  {0xaba4, 0x13d4, 0x0, 0x0},
  {0xaba5, 0x13d5, 0x0, 0x0},
  {0xaba6, 0x13d6, 0x0, 0x0},
  {0xaba7, 0x13d7, 0x0, 0x0},
  {0xaba8, 0x13d8, 0x0, 0x0},
  {0xaba9, 0x13d9, 0x0, 0x0},
  {0xabaa, 0x13da, 0x0, 0x0},
  {0xabab, 0x13db, 0x0, 0x0},
  {0xabac, 0x13dc, 0x0, 0x0},
  {0xabad, 0x13dd, 0x0, 0x0},
  {0xabae, 0x13de, 0x0, 0x0},
  {0xabaf, 0x13df, 0x0, 0x0},
  {0xabb0, 0x13e0, 0x0, 0x0},
  {0xabb1, 0x13e1, 0x0, 0x0},
  {0xabb2, 0x13e2, 0x0, 0x0},
  {0xabb3, 0x13e3, 0x0, 0x0},
  {0xabb4, 0x13e4, 0x0, 0x0},
  {0xabb5, 0x13e5, 0x0, 0x0},
  {0xabb6, 0x13e6, 0x0, 0x0},
  {0xabb7, 0x13e7, 0x0, 0x0},
  {0xabb8, 0x13e8, 0x0, 0x0},
  {0xabb9, 0x13e9, 0x0, 0x0},
  {0xabba, 0x13ea, 0x0, 0x0},
  {0xabbb, 0x13eb, 0x0, 0x0},
  {0xabbc, 0x13ec, 0x0, 0x0},
  {0xabbd, 0x13ed, 0x0, 0x0},
  {0xabbe, 0x13ee, 0x0, 0x0},
  {0xabbf, 0x13ef, 0x0, 0x0},
  {0xfb00, 0x46, 0x46, 0x0},
  {0xfb01, 0x46, 0x49, 0x0},
  {0xfb02, 0x46, 0x4c, 0x0},
  {0xfb03, 0x46, 0x46, 0x49},
  {0xfb04, 0x46, 0x46, 0x4c},
  {0xfb05, 0x53, 0x54, 0x0},
  {0xfb06, 0x53, 0x54, 0x0},
  {0xfb13, 0x544, 0x546, 0x0},
  {0xfb14, 0x544, 0x535, 0x0},
  {0xfb15, 0x544, 0x53b, 0x0},
  {0xfb16, 0x54e, 0x546, 0x0},
  {0xfb17, 0x544, 0x53d, 0x0},
  {0xff41, 0xff21, 0x0, 0x0},
  {0xff42, 0xff22, 0x0, 0x0},
  {0xff43, 0xff23, 0x0, 0x0},
  {0xff44, 0xff24, 0x0, 0x0},
  {0xff45, 0xff25, 0x0, 0x0},
  {0xff46, 0xff26, 0x0, 0x0},
  {0xff47, 0xff27, 0x0, 0x0},
  {0xff48, 0xff28, 0x0, 0x0},
  {0xff49, 0xff29, 0x0, 0x0},
  {0xff4a, 0xff2a, 0x0, 0x0},
  {0xff4b, 0xff2b, 0x0, 0x0},
  {0xff4c, 0xff2c, 0x0, 0x0},
  {0xff4d, 0xff2d, 0x0, 0x0},
  {0xff4e, 0xff2e, 0x0, 0x0},
  {0xff4f, 0xff2f, 0x0, 0x0},
  {0xff50, 0xff30, 0x0, 0x0},
  {0xff51, 0xff31, 0x0, 0x0},
  {0xff52, 0xff32, 0x0, 0x0},
  {0xff53, 0xff33, 0x0, 0x0},
  {0xff54, 0xff34, 0x0, 0x0},
  {0xff55, 0xff35, 0x0, 0x0},
  {0xff56, 0xff36, 0x0, 0x0},
  {0xff57, 0xff37, 0x0, 0x0},
  {0xff58, 0xff38, 0x0, 0x0},
  {0xff59, 0xff39, 0x0, 0x0},
  {0xff5a, 0xff3a, 0x0, 0x0},
  {0x10428, 0x10400, 0x0, 0x0},
  {0x10429, 0x10401, 0x0, 0x0},
  {0x1042a, 0x10402, 0x0, 0x0},
  {0x1042b, 0x10403, 0x0, 0x0},
  {0x1042c, 0x10404, 0x0, 0x0},
  {0x1042d, 0x10405, 0x0, 0x0},
  {0x1042e, 0x10406, 0x0, 0x0},
  {0x1042f, 0x10407, 0x0, 0x0},
  {0x10430, 0x10408, 0x0, 0x0},
  {0x10431, 0x10409, 0x0, 0x0},
  {0x10432, 0x1040a, 0x0, 0x0},
  {0x10433, 0x1040b, 0x0, 0x0},
  {0x10434, 0x1040c, 0x0, 0x0},
  {0x10435, 0x1040d, 0x0, 0x0},
  {0x10436, 0x1040e, 0x0, 0x0},
  {0x10437, 0x1040f, 0x0, 0x0},
  {0x10438, 0x10410, 0x0, 0x0},
  {0x10439, 0x10411, 0x0, 0x0},
  {0x1043a, 0x10412, 0x0, 0x0},
  {0x1043b, 0x10413, 0x0, 0x0},
  {0x1043c, 0x10414, 0x0, 0x0},
  {0x1043d, 0x10415, 0x0, 0x0},
  {0x1043e, 0x10416, 0x0, 0x0},
  {0x1043f, 0x10417, 0x0, 0x0},
  {0x10440, 0x10418, 0x0, 0x0},
  {0x10441, 0x10419, 0x0, 0x0},
  {0x10442, 0x1041a, 0x0, 0x0},
  {0x10443, 0x1041b, 0x0, 0x0},
  {0x10444, 0x1041c, 0x0, 0x0},
  {0x10445, 0x1041d, 0x0, 0x0},
  {0x10446, 0x1041e, 0x0, 0x0},
  {0x10447, 0x1041f, 0x0, 0x0},
  {0x10448, 0x10420, 0x0, 0x0},
  {0x10449, 0x10421, 0x0, 0x0},
  {0x1044a, 0x10422, 0x0, 0x0},
  {0x1044b, 0x10423, 0x0, 0x0},
  {0x1044c, 0x10424, 0x0, 0x0},
  {0x1044d, 0x10425, 0x0, 0x0},
  {0x1044e, 0x10426, 0x0, 0x0},
  {0x1044f, 0x10427, 0x0, 0x0},
  {0x104d8, 0x104b0, 0x0, 0x0},
  {0x104d9, 0x104b1, 0x0, 0x0},
  {0x104da, 0x104b2, 0x0, 0x0},
  {0x104db, 0x104b3, 0x0, 0x0},
  {0x104dc, 0x104b4, 0x0, 0x0},
  {0x104dd, 0x104b5, 0x0, 0x0},
  {0x104de, 0x104b6, 0x0, 0x0},
  {0x104df, 0x104b7, 0x0, 0x0},
  {0x104e0, 0x104b8, 0x0, 0x0},
  {0x104e1, 0x104b9, 0x0, 0x0},
  {0x104e2, 0x104ba, 0x0, 0x0},
  {0x104e3, 0x104bb, 0x0, 0x0},
  {0x104e4, 0x104bc, 0x0, 0x0},
  {0x104e5, 0x104bd, 0x0, 0x0},
  {0x104e6, 0x104be, 0x0, 0x0},
  {0x104e7, 0x104bf, 0x0, 0x0},
  {0x104e8, 0x104c0, 0x0, 0x0},
  {0x104e9, 0x104c1, 0x0, 0x0},
  {0x104ea, 0x104c2, 0x0, 0x0},
  {0x104eb, 0x104c3, 0x0, 0x0},
  {0x104ec, 0x104c4, 0x0, 0x0},
  {0x104ed, 0x104c5, 0x0, 0x0},
  {0x104ee, 0x104c6, 0x0, 0x0},
  {0x104ef, 0x104c7, 0x0, 0x0},
  {0x104f0, 0x104c8, 0x0, 0x0},
  {0x104f1, 0x104c9, 0x0, 0x0},
  {0x104f2, 0x104ca, 0x0, 0x0},
  {0x104f3, 0x104cb, 0x0, 0x0},
  {0x104f4, 0x104cc, 0x0, 0x0},
  {0x104f5, 0x104cd, 0x0, 0x0},
  {0x104f6, 0x104ce, 0x0, 0x0},
  {0x104f7, 0x104cf, 0x0, 0x0},
  {0x104f8, 0x104d0, 0x0, 0x0},
  {0x104f9, 0x104d1, 0x0, 0x0},
  {0x104fa, 0x104d2, 0x0, 0x0},
  {0x104fb, 0x104d3, 0x0, 0x0},
  {0x10597, 0x10570, 0x0, 0x0},
  {0x10598, 0x10571, 0x0, 0x0},
  {0x10599, 0x10572, 0x0, 0x0},
  {0x1059a, 0x10573, 0x0, 0x0},
  {0x1059b, 0x10574, 0x0, 0x0},
  {0x1059c, 0x10575, 0x0, 0x0},
  {0x1059d, 0x10576, 0x0, 0x0},
  {0x1059e, 0x10577, 0x0, 0x0},
  {0x1059f, 0x10578, 0x0, 0x0},
  {0x105a0, 0x10579, 0x0, 0x0},
  {0x105a1, 0x1057a, 0x0, 0x0},
  {0x105a3, 0x1057c, 0x0, 0x0},
  {0x105a4, 0x1057d, 0x0, 0x0},
  {0x105a5, 0x1057e, 0x0, 0x0},
  {0x105a6, 0x1057f, 0x0, 0x0},
  {0x105a7, 0x10580, 0x0, 0x0},
  {0x105a8, 0x10581, 0x0, 0x0},
  {0x105a9, 0x10582, 0x0, 0x0},
  {0x105aa, 0x10583, 0x0, 0x0},
  {0x105ab, 0x10584, 0x0, 0x0},
  {0x105ac, 0x10585, 0x0, 0x0},
  {0x105ad, 0x10586, 0x0, 0x0},
  {0x105ae, 0x10587, 0x0, 0x0},
  {0x105af, 0x10588, 0x0, 0x0},
  {0x105b0, 0x10589, 0x0, 0x0},
  {0x105b1, 0x1058a, 0x0, 0x0},
  {0x105b3, 0x1058c, 0x0, 0x0},
  {0x105b4, 0x1058d, 0x0, 0x0},
  {0x105b5, 0x1058e, 0x0, 0x0},
  {0x105b6, 0x1058f, 0x0, 0x0},
  {0x105b7, 0x10590, 0x0, 0x0},
  {0x105b8, 0x10591, 0x0, 0x0},
  {0x105b9, 0x10592, 0x0, 0x0},
  {0x105bb, 0x10594, 0x0, 0x0},
  {0x105bc, 0x10595, 0x0, 0x0},
  {0x10cc0, 0x10c80, 0x0, 0x0},
  {0x10cc1, 0x10c81, 0x0, 0x0},
  {0x10cc2, 0x10c82, 0x0, 0x0},
  {0x10cc3, 0x10c83, 0x0, 0x0},
  {0x10cc4, 0x10c84, 0x0, 0x0},
  {0x10cc5, 0x10c85, 0x0, 0x0},
  {0x10cc6, 0x10c86, 0x0, 0x0},
  {0x10cc7, 0x10c87, 0x0, 0x0},
  {0x10cc8, 0x10c88, 0x0, 0x0},
  {0x10cc9, 0x10c89, 0x0, 0x0},
  {0x10cca, 0x10c8a, 0x0, 0x0},
  {0x10ccb, 0x10c8b, 0x0, 0x0},
  {0x10ccc, 0x10c8c, 0x0, 0x0},
  {0x10ccd, 0x10c8d, 0x0, 0x0},
  {0x10cce, 0x10c8e, 0x0, 0x0},
  {0x10ccf, 0x10c8f, 0x0, 0x0},
  {0x10cd0, 0x10c90, 0x0, 0x0},
  {0x10cd1, 0x10c91, 0x0, 0x0},
  {0x10cd2, 0x10c92, 0x0, 0x0},
  {0x10cd3, 0x10c93, 0x0, 0x0},
  {0x10cd4, 0x10c94, 0x0, 0x0},
  {0x10cd5, 0x10c95, 0x0, 0x0},
  {0x10cd6, 0x10c96, 0x0, 0x0},
  {0x10cd7, 0x10c97, 0x0, 0x0},
  {0x10cd8, 0x10c98, 0x0, 0x0},
  {0x10cd9, 0x10c99, 0x0, 0x0},
  {0x10cda, 0x10c9a, 0x0, 0x0},
  {0x10cdb, 0x10c9b, 0x0, 0x0},
  {0x10cdc, 0x10c9c, 0x0, 0x0},
  {0x10cdd, 0x10c9d, 0x0, 0x0},
  {0x10cde, 0x10c9e, 0x0, 0x0},
  {0x10cdf, 0x10c9f, 0x0, 0x0},
  {0x10ce0, 0x10ca0, 0x0, 0x0},
  {0x10ce1, 0x10ca1, 0x0, 0x0},
  {0x10ce2, 0x10ca2, 0x0, 0x0},
  {0x10ce3, 0x10ca3, 0x0, 0x0},
  {0x10ce4, 0x10ca4, 0x0, 0x0},
  {0x10ce5, 0x10ca5, 0x0, 0x0},
  {0x10ce6, 0x10ca6, 0x0, 0x0},
  {0x10ce7, 0x10ca7, 0x0, 0x0},
  {0x10ce8, 0x10ca8, 0x0, 0x0},
  {0x10ce9, 0x10ca9, 0x0, 0x0},
  {0x10cea, 0x10caa, 0x0, 0x0},
  {0x10ceb, 0x10cab, 0x0, 0x0},
  {0x10cec, 0x10cac, 0x0, 0x0},
  {0x10ced, 0x10cad, 0x0, 0x0},
  {0x10cee, 0x10cae, 0x0, 0x0},
  {0x10cef, 0x10caf, 0x0, 0x0},
  {0x10cf0, 0x10cb0, 0x0, 0x0},
  {0x10cf1, 0x10cb1, 0x0, 0x0},
  {0x10cf2, 0x10cb2, 0x0, 0x0},
  {0x10d70, 0x10d50, 0x0, 0x0},
  {0x10d71, 0x10d51, 0x0, 0x0},
  {0x10d72, 0x10d52, 0x0, 0x0},
  {0x10d73, 0x10d53, 0x0, 0x0},
  {0x10d74, 0x10d54, 0x0, 0x0},
  {0x10d75, 0x10d55, 0x0, 0x0},
  {0x10d76, 0x10d56, 0x0, 0x0},
  {0x10d77, 0x10d57, 0x0, 0x0},
  {0x10d78, 0x10d58, 0x0, 0x0},
  {0x10d79, 0x10d59, 0x0, 0x0},
  {0x10d7a, 0x10d5a, 0x0, 0x0},
  {0x10d7b, 0x10d5b, 0x0, 0x0},
  {0x10d7c, 0x10d5c, 0x0, 0x0},
  {0x10d7d, 0x10d5d, 0x0, 0x0},
  {0x10d7e, 0x10d5e, 0x0, 0x0},
  {0x10d7f, 0x10d5f, 0x0, 0x0},
  {0x10d80, 0x10d60, 0x0, 0x0},
  {0x10d81, 0x10d61, 0x0, 0x0},
  {0x10d82, 0x10d62, 0x0, 0x0},
  {0x10d83, 0x10d63, 0x0, 0x0},
  {0x10d84, 0x10d64, 0x0, 0x0},
  {0x10d85, 0x10d65, 0x0, 0x0},
  {0x118c0, 0x118a0, 0x0, 0x0},
  {0x118c1, 0x118a1, 0x0, 0x0},
  {0x118c2, 0x118a2, 0x0, 0x0},
  {0x118c3, 0x118a3, 0x0, 0x0},
  {0x118c4, 0x118a4, 0x0, 0x0},
  {0x118c5, 0x118a5, 0x0, 0x0},
  {0x118c6, 0x118a6, 0x0, 0x0},
  {0x118c7, 0x118a7, 0x0, 0x0},
  {0x118c8, 0x118a8, 0x0, 0x0},
  {0x118c9, 0x118a9, 0x0, 0x0},
  {0x118ca, 0x118aa, 0x0, 0x0},
  {0x118cb, 0x118ab, 0x0, 0x0},
  {0x118cc, 0x118ac, 0x0, 0x0},
  {0x118cd, 0x118ad, 0x0, 0x0},
  {0x118ce, 0x118ae, 0x0, 0x0},
  {0x118cf, 0x118af, 0x0, 0x0},
  {0x118d0, 0x118b0, 0x0, 0x0},
  {0x118d1, 0x118b1, 0x0, 0x0},
  {0x118d2, 0x118b2, 0x0, 0x0},
  {0x118d3, 0x118b3, 0x0, 0x0},
  {0x118d4, 0x118b4, 0x0, 0x0},
  {0x118d5, 0x118b5, 0x0, 0x0},
  {0x118d6, 0x118b6, 0x0, 0x0},
  {0x118d7, 0x118b7, 0x0, 0x0},
  {0x118d8, 0x118b8, 0x0, 0x0},
  {0x118d9, 0x118b9, 0x0, 0x0},
  {0x118da, 0x118ba, 0x0, 0x0},
  {0x118db, 0x118bb, 0x0, 0x0},
  {0x118dc, 0x118bc, 0x0, 0x0},
  {0x118dd, 0x118bd, 0x0, 0x0},
  {0x118de, 0x118be, 0x0, 0x0},
  {0x118df, 0x118bf, 0x0, 0x0},
  {0x16e60, 0x16e40, 0x0, 0x0},
  {0x16e61, 0x16e41, 0x0, 0x0},
  {0x16e62, 0x16e42, 0x0, 0x0},
  {0x16e63, 0x16e43, 0x0, 0x0},
  {0x16e64, 0x16e44, 0x0, 0x0},
  {0x16e65, 0x16e45, 0x0, 0x0},
  {0x16e66, 0x16e46, 0x0, 0x0},
  {0x16e67, 0x16e47, 0x0, 0x0},
  {0x16e68, 0x16e48, 0x0, 0x0},
  {0x16e69, 0x16e49, 0x0, 0x0},
  {0x16e6a, 0x16e4a, 0x0, 0x0},
  {0x16e6b, 0x16e4b, 0x0, 0x0},
  {0x16e6c, 0x16e4c, 0x0, 0x0},
  {0x16e6d, 0x16e4d, 0x0, 0x0},
  {0x16e6e, 0x16e4e, 0x0, 0x0},
  {0x16e6f, 0x16e4f, 0x0, 0x0},
  {0x16e70, 0x16e50, 0x0, 0x0},
  {0x16e71, 0x16e51, 0x0, 0x0},
  {0x16e72, 0x16e52, 0x0, 0x0},
  {0x16e73, 0x16e53, 0x0, 0x0},
  {0x16e74, 0x16e54, 0x0, 0x0},
  {0x16e75, 0x16e55, 0x0, 0x0},
  {0x16e76, 0x16e56, 0x0, 0x0},
  {0x16e77, 0x16e57, 0x0, 0x0},
  {0x16e78, 0x16e58, 0x0, 0x0},
  {0x16e79, 0x16e59, 0x0, 0x0},
  {0x16e7a, 0x16e5a, 0x0, 0x0},
  {0x16e7b, 0x16e5b, 0x0, 0x0},
  {0x16e7c, 0x16e5c, 0x0, 0x0},
  {0x16e7d, 0x16e5d, 0x0, 0x0},
  {0x16e7e, 0x16e5e, 0x0, 0x0},
  {0x16e7f, 0x16e5f, 0x0, 0x0},
  {0x16ebb, 0x16ea0, 0x0, 0x0},
  {0x16ebc, 0x16ea1, 0x0, 0x0},
  {0x16ebd, 0x16ea2, 0x0, 0x0},
  {0x16ebe, 0x16ea3, 0x0, 0x0},
  {0x16ebf, 0x16ea4, 0x0, 0x0},
  {0x16ec0, 0x16ea5, 0x0, 0x0},
  {0x16ec1, 0x16ea6, 0x0, 0x0},
  {0x16ec2, 0x16ea7, 0x0, 0x0},
  {0x16ec3, 0x16ea8, 0x0, 0x0},
  {0x16ec4, 0x16ea9, 0x0, 0x0},
  {0x16ec5, 0x16eaa, 0x0, 0x0},
  {0x16ec6, 0x16eab, 0x0, 0x0},
  {0x16ec7, 0x16eac, 0x0, 0x0},
  {0x16ec8, 0x16ead, 0x0, 0x0},
  {0x16ec9, 0x16eae, 0x0, 0x0},
  {0x16eca, 0x16eaf, 0x0, 0x0},
  {0x16ecb, 0x16eb0, 0x0, 0x0},
  {0x16ecc, 0x16eb1, 0x0, 0x0},
  {0x16ecd, 0x16eb2, 0x0, 0x0},
  {0x16ece, 0x16eb3, 0x0, 0x0},
  {0x16ecf, 0x16eb4, 0x0, 0x0},
  {0x16ed0, 0x16eb5, 0x0, 0x0},
  {0x16ed1, 0x16eb6, 0x0, 0x0},
  {0x16ed2, 0x16eb7, 0x0, 0x0},
  {0x16ed3, 0x16eb8, 0x0, 0x0},
  {0x1e922, 0x1e900, 0x0, 0x0},
  {0x1e923, 0x1e901, 0x0, 0x0},
  {0x1e924, 0x1e902, 0x0, 0x0},
  {0x1e925, 0x1e903, 0x0, 0x0},
  {0x1e926, 0x1e904, 0x0, 0x0},
  {0x1e927, 0x1e905, 0x0, 0x0},
  {0x1e928, 0x1e906, 0x0, 0x0},
  {0x1e929, 0x1e907, 0x0, 0x0},
  {0x1e92a, 0x1e908, 0x0, 0x0},
  {0x1e92b, 0x1e909, 0x0, 0x0},
  {0x1e92c, 0x1e90a, 0x0, 0x0},
  {0x1e92d, 0x1e90b, 0x0, 0x0},
  {0x1e92e, 0x1e90c, 0x0, 0x0},
  {0x1e92f, 0x1e90d, 0x0, 0x0},
  {0x1e930, 0x1e90e, 0x0, 0x0},
  {0x1e931, 0x1e90f, 0x0, 0x0},
  {0x1e932, 0x1e910, 0x0, 0x0},
  {0x1e933, 0x1e911, 0x0, 0x0},
  {0x1e934, 0x1e912, 0x0, 0x0},
  {0x1e935, 0x1e913, 0x0, 0x0},
  {0x1e936, 0x1e914, 0x0, 0x0},
  {0x1e937, 0x1e915, 0x0, 0x0},
  {0x1e938, 0x1e916, 0x0, 0x0},
  {0x1e939, 0x1e917, 0x0, 0x0},
  {0x1e93a, 0x1e918, 0x0, 0x0},
  {0x1e93b, 0x1e919, 0x0, 0x0},
  {0x1e93c, 0x1e91a, 0x0, 0x0},
  {0x1e93d, 0x1e91b, 0x0, 0x0},
  {0x1e93e, 0x1e91c, 0x0, 0x0},
  {0x1e93f, 0x1e91d, 0x0, 0x0},
  {0x1e940, 0x1e91e, 0x0, 0x0},
  {0x1e941, 0x1e91f, 0x0, 0x0},
  {0x1e942, 0x1e920, 0x0, 0x0},
  {0x1e943, 0x1e921, 0x0, 0x0},
};
static const uint32_t case_lower[1488][4] = {
  {0x41, 0x61, 0x0, 0x0},
  {0x42, 0x62, 0x0, 0x0},
  {0x43, 0x63, 0x0, 0x0},
  {0x44, 0x64, 0x0, 0x0},
  {0x45, 0x65, 0x0, 0x0},
  {0x46, 0x66, 0x0, 0x0},
  {0x47, 0x67, 0x0, 0x0},
  {0x48, 0x68, 0x0, 0x0},
  {0x49, 0x69, 0x0, 0x0},
  {0x4a, 0x6a, 0x0, 0x0},
  {0x4b, 0x6b, 0x0, 0x0},
  {0x4c, 0x6c, 0x0, 0x0},
  {0x4d, 0x6d, 0x0, 0x0},
  {0x4e, 0x6e, 0x0, 0x0},
  {0x4f, 0x6f, 0x0, 0x0},
  {0x50, 0x70, 0x0, 0x0},
  {0x51, 0x71, 0x0, 0x0},
  {0x52, 0x72, 0x0, 0x0},
  {0x53, 0x73, 0x0, 0x0},
  {0x54, 0x74, 0x0, 0x0},
  {0x55, 0x75, 0x0, 0x0},
  {0x56, 0x76, 0x0, 0x0},
  {0x57, 0x77, 0x0, 0x0},
  {0x58, 0x78, 0x0, 0x0},
  {0x59, 0x79, 0x0, 0x0},
  {0x5a, 0x7a, 0x0, 0x0},
  {0xc0, 0xe0, 0x0, 0x0},
  {0xc1, 0xe1, 0x0, 0x0},
  {0xc2, 0xe2, 0x0, 0x0},
  {0xc3, 0xe3, 0x0, 0x0},
  {0xc4, 0xe4, 0x0, 0x0},
  {0xc5, 0xe5, 0x0, 0x0},
  {0xc6, 0xe6, 0x0, 0x0},
  {0xc7, 0xe7, 0x0, 0x0},
  {0xc8, 0xe8, 0x0, 0x0},
  {0xc9, 0xe9, 0x0, 0x0},
  {0xca, 0xea, 0x0, 0x0},
  {0xcb, 0xeb, 0x0, 0x0},
  {0xcc, 0xec, 0x0, 0x0},
  {0xcd, 0xed, 0x0, 0x0},
  {0xce, 0xee, 0x0, 0x0},
  {0xcf, 0xef, 0x0, 0x0},
  {0xd0, 0xf0, 0x0, 0x0},
  {0xd1, 0xf1, 0x0, 0x0},
  {0xd2, 0xf2, 0x0, 0x0},
  {0xd3, 0xf3, 0x0, 0x0},
  {0xd4, 0xf4, 0x0, 0x0},
  {0xd5, 0xf5, 0x0, 0x0},
  {0xd6, 0xf6, 0x0, 0x0},
  {0xd8, 0xf8, 0x0, 0x0},
  {0xd9, 0xf9, 0x0, 0x0},
  {0xda, 0xfa, 0x0, 0x0},
  {0xdb, 0xfb, 0x0, 0x0},
  {0xdc, 0xfc, 0x0, 0x0},
  {0xdd, 0xfd, 0x0, 0x0},
  {0xde, 0xfe, 0x0, 0x0},
  {0x100, 0x101, 0x0, 0x0},
  {0x102, 0x103, 0x0, 0x0},
  {0x104, 0x105, 0x0, 0x0},
  {0x106, 0x107, 0x0, 0x0},
  {0x108, 0x109, 0x0, 0x0},
  {0x10a, 0x10b, 0x0, 0x0},
  {0x10c, 0x10d, 0x0, 0x0},
  {0x10e, 0x10f, 0x0, 0x0},
  {0x110, 0x111, 0x0, 0x0},
  {0x112, 0x113, 0x0, 0x0},
  {0x114, 0x115, 0x0, 0x0},
  {0x116, 0x117, 0x0, 0x0},
  {0x118, 0x119, 0x0, 0x0},
  {0x11a, 0x11b, 0x0, 0x0},
  {0x11c, 0x11d, 0x0, 0x0},
  {0x11e, 0x11f, 0x0, 0x0},
  {0x120, 0x121, 0x0, 0x0},
  {0x122, 0x123, 0x0, 0x0},
  {0x124, 0x125, 0x0, 0x0},
  {0x126, 0x127, 0x0, 0x0},
  {0x128, 0x129, 0x0, 0x0},
  {0x12a, 0x12b, 0x0, 0x0},
  {0x12c, 0x12d, 0x0, 0x0},
  {0x12e, 0x12f, 0x0, 0x0},
  {0x130, 0x69, 0x307, 0x0},
  {0x132, 0x133, 0x0, 0x0},
  {0x134, 0x135, 0x0, 0x0},
  {0x136, 0x137, 0x0, 0x0},
  {0x139, 0x13a, 0x0, 0x0},
  {0x13b, 0x13c, 0x0, 0x0},
  {0x13d, 0x13e, 0x0, 0x0},
  {0x13f, 0x140, 0x0, 0x0},
  {0x141, 0x142, 0x0, 0x0},
  {0x143, 0x144, 0x0, 0x0},
  {0x145, 0x146, 0x0, 0x0},
  {0x147, 0x148, 0x0, 0x0},
  {0x14a, 0x14b, 0x0, 0x0},
  {0x14c, 0x14d, 0x0, 0x0},
  {0x14e, 0x14f, 0x0, 0x0},
  {0x150, 0x151, 0x0, 0x0},
  {0x152, 0x153, 0x0, 0x0},
  {0x154, 0x155, 0x0, 0x0},
  {0x156, 0x157, 0x0, 0x0},
  {0x158, 0x159, 0x0, 0x0},
  {0x15a, 0x15b, 0x0, 0x0},
  {0x15c, 0x15d, 0x0, 0x0},
  {0x15e, 0x15f, 0x0, 0x0},
  {0x160, 0x161, 0x0, 0x0},
  {0x162, 0x163, 0x0, 0x0},
  {0x164, 0x165, 0x0, 0x0},
  {0x166, 0x167, 0x0, 0x0},
  {0x168, 0x169, 0x0, 0x0},
  {0x16a, 0x16b, 0x0, 0x0},
  {0x16c, 0x16d, 0x0, 0x0},
  {0x16e, 0x16f, 0x0, 0x0},
  {0x170, 0x171, 0x0, 0x0},
  {0x172, 0x173, 0x0, 0x0},
  {0x174, 0x175, 0x0, 0x0},
  {0x176, 0x177, 0x0, 0x0},
  {0x178, 0xff, 0x0, 0x0},
  {0x179, 0x17a, 0x0, 0x0},
  {0x17b, 0x17c, 0x0, 0x0},
  {0x17d, 0x17e, 0x0, 0x0},
  {0x181, 0x253, 0x0, 0x0},
  {0x182, 0x183, 0x0, 0x0},
  {0x184, 0x185, 0x0, 0x0},
  {0x186, 0x254, 0x0, 0x0},
  {0x187, 0x188, 0x0, 0x0},
  {0x189, 0x256, 0x0, 0x0},
  {0x18a, 0x257, 0x0, 0x0},
  {0x18b, 0x18c, 0x0, 0x0},
  {0x18e, 0x1dd, 0x0, 0x0},
  {0x18f, 0x259, 0x0, 0x0},
  {0x190, 0x25b, 0x0, 0x0},
  {0x191, 0x192, 0x0, 0x0},
  {0x193, 0x260, 0x0, 0x0},
  {0x194, 0x263, 0x0, 0x0},
  {0x196, 0x269, 0x0, 0x0},
  {0x197, 0x268, 0x0, 0x0},
  {0x198, 0x199, 0x0, 0x0},
  {0x19c, 0x26f, 0x0, 0x0},
  {0x19d, 0x272, 0x0, 0x0},
  {0x19f, 0x275, 0x0, 0x0},
  {0x1a0, 0x1a1, 0x0, 0x0},
  {0x1a2, 0x1a3, 0x0, 0x0},
  {0x1a4, 0x1a5, 0x0, 0x0},
  {0x1a6, 0x280, 0x0, 0x0},
  {0x1a7, 0x1a8, 0x0, 0x0},
  {0x1a9, 0x283, 0x0, 0x0},
  {0x1ac, 0x1ad, 0x0, 0x0},
  {0x1ae, 0x288, 0x0, 0x0},
  {0x1af, 0x1b0, 0x0, 0x0},
  {0x1b1, 0x28a, 0x0, 0x0},
  {0x1b2, 0x28b, 0x0, 0x0},
  {0x1b3, 0x1b4, 0x0, 0x0},
  {0x1b5, 0x1b6, 0x0, 0x0},
  {0x1b7, 0x292, 0x0, 0x0},
  {0x1b8, 0x1b9, 0x0, 0x0},
  {0x1bc, 0x1bd, 0x0, 0x0},
  {0x1c4, 0x1c6, 0x0, 0x0},
  {0x1c5, 0x1c6, 0x0, 0x0},
  {0x1c7, 0x1c9, 0x0, 0x0},
  {0x1c8, 0x1c9, 0x0, 0x0},
  {0x1ca, 0x1cc, 0x0, 0x0},
  {0x1cb, 0x1cc, 0x0, 0x0},
  {0x1cd, 0x1ce, 0x0, 0x0},
  {0x1cf, 0x1d0, 0x0, 0x0},
  {0x1d1, 0x1d2, 0x0, 0x0},
  {0x1d3, 0x1d4, 0x0, 0x0},
  {0x1d5, 0x1d6, 0x0, 0x0},
  {0x1d7, 0x1d8, 0x0, 0x0},
  {0x1d9, 0x1da, 0x0, 0x0},
  {0x1db, 0x1dc, 0x0, 0x0},
  {0x1de, 0x1df, 0x0, 0x0},
  {0x1e0, 0x1e1, 0x0, 0x0},
  {0x1e2, 0x1e3, 0x0, 0x0},
  {0x1e4, 0x1e5, 0x0, 0x0},
  {0x1e6, 0x1e7, 0x0, 0x0},
  {0x1e8, 0x1e9, 0x0, 0x0},
  {0x1ea, 0x1eb, 0x0, 0x0},
  {0x1ec, 0x1ed, 0x0, 0x0},
  {0x1ee, 0x1ef, 0x0, 0x0},
  {0x1f1, 0x1f3, 0x0, 0x0},
  {0x1f2, 0x1f3, 0x0, 0x0},
  {0x1f4, 0x1f5, 0x0, 0x0},
  {0x1f6, 0x195, 0x0, 0x0},
  {0x1f7, 0x1bf, 0x0, 0x0},
  {0x1f8, 0x1f9, 0x0, 0x0},
  {0x1fa, 0x1fb, 0x0, 0x0},
  {0x1fc, 0x1fd, 0x0, 0x0},
  {0x1fe, 0x1ff, 0x0, 0x0},
  {0x200, 0x201, 0x0, 0x0},
  {0x202, 0x203, 0x0, 0x0},
  {0x204, 0x205, 0x0, 0x0},
  {0x206, 0x207, 0x0, 0x0},
  {0x208, 0x209, 0x0, 0x0},
  {0x20a, 0x20b, 0x0, 0x0},
  {0x20c, 0x20d, 0x0, 0x0},
  {0x20e, 0x20f, 0x0, 0x0},
  {0x210, 0x211, 0x0, 0x0},
  {0x212, 0x213, 0x0, 0x0},
  {0x214, 0x215, 0x0, 0x0},
  {0x216, 0x217, 0x0, 0x0},
  {0x218, 0x219, 0x0, 0x0},
  {0x21a, 0x21b, 0x0, 0x0},
  {0x21c, 0x21d, 0x0, 0x0},
  {0x21e, 0x21f, 0x0, 0x0},
  {0x220, 0x19e, 0x0, 0x0},
  {0x222, 0x223, 0x0, 0x0},
  {0x224, 0x225, 0x0, 0x0},
  {0x226, 0x227, 0x0, 0x0},
  {0x228, 0x229, 0x0, 0x0},
  {0x22a, 0x22b, 0x0, 0x0},
  {0x22c, 0x22d, 0x0, 0x0},
  {0x22e, 0x22f, 0x0, 0x0},
  {0x230, 0x231, 0x0, 0x0},
  {0x232, 0x233, 0x0, 0x0},
  {0x23a, 0x2c65, 0x0, 0x0},
  {0x23b, 0x23c, 0x0, 0x0},
  {0x23d, 0x19a, 0x0, 0x0},
  {0x23e, 0x2c66, 0x0, 0x0},
  {0x241, 0x242, 0x0, 0x0},
  {0x243, 0x180, 0x0, 0x0},
  {0x244, 0x289, 0x0, 0x0},
  {0x245, 0x28c, 0x0, 0x0},
  {0x246, 0x247, 0x0, 0x0},
  {0x248, 0x249, 0x0, 0x0},
  {0x24a, 0x24b, 0x0, 0x0},
  {0x24c, 0x24d, 0x0, 0x0},
  {0x24e, 0x24f, 0x0, 0x0},
  {0x370, 0x371, 0x0, 0x0},
  {0x372, 0x373, 0x0, 0x0},
  {0x376, 0x377, 0x0, 0x0},
  {0x37f, 0x3f3, 0x0, 0x0},
  {0x386, 0x3ac, 0x0, 0x0},
  {0x388, 0x3ad, 0x0, 0x0},
  {0x389, 0x3ae, 0x0, 0x0},
  {0x38a, 0x3af, 0x0, 0x0},
  {0x38c, 0x3cc, 0x0, 0x0},
  {0x38e, 0x3cd, 0x0, 0x0},
  {0x38f, 0x3ce, 0x0, 0x0},
  {0x391, 0x3b1, 0x0, 0x0},
  {0x392, 0x3b2, 0x0, 0x0},
  {0x393, 0x3b3, 0x0, 0x0},
  {0x394, 0x3b4, 0x0, 0x0},
  {0x395, 0x3b5, 0x0, 0x0},
  {0x396, 0x3b6, 0x0, 0x0},
  {0x397, 0x3b7, 0x0, 0x0},
  {0x398, 0x3b8, 0x0, 0x0},
  {0x399, 0x3b9, 0x0, 0x0},
  {0x39a, 0x3ba, 0x0, 0x0},
  {0x39b, 0x3bb, 0x0, 0x0},
  {0x39c, 0x3bc, 0x0, 0x0},
  {0x39d, 0x3bd, 0x0, 0x0},
  {0x39e, 0x3be, 0x0, 0x0},
  {0x39f, 0x3bf, 0x0, 0x0},
  {0x3a0, 0x3c0, 0x0, 0x0},
  {0x3a1, 0x3c1, 0x0, 0x0},
  {0x3a3, 0x3c3, 0x0, 0x0},
  {0x3a4, 0x3c4, 0x0, 0x0},
  {0x3a5, 0x3c5, 0x0, 0x0},
  {0x3a6, 0x3c6, 0x0, 0x0},
  {0x3a7, 0x3c7, 0x0, 0x0},
  {0x3a8, 0x3c8, 0x0, 0x0},
  {0x3a9, 0x3c9, 0x0, 0x0},
  {0x3aa, 0x3ca, 0x0, 0x0},
  {0x3ab, 0x3cb, 0x0, 0x0},
  {0x3cf, 0x3d7, 0x0, 0x0},
  {0x3d8, 0x3d9, 0x0, 0x0},
  {0x3da, 0x3db, 0x0, 0x0},
  {0x3dc, 0x3dd, 0x0, 0x0},
  {0x3de, 0x3df, 0x0, 0x0},
  {0x3e0, 0x3e1, 0x0, 0x0},
  {0x3e2, 0x3e3, 0x0, 0x0},
  {0x3e4, 0x3e5, 0x0, 0x0},
  {0x3e6, 0x3e7, 0x0, 0x0},
  {0x3e8, 0x3e9, 0x0, 0x0},
  {0x3ea, 0x3eb, 0x0, 0x0},
  {0x3ec, 0x3ed, 0x0, 0x0},
  {0x3ee, 0x3ef, 0x0, 0x0},
  {0x3f4, 0x3b8, 0x0, 0x0},
  {0x3f7, 0x3f8, 0x0, 0x0},
  {0x3f9, 0x3f2, 0x0, 0x0},
  {0x3fa, 0x3fb, 0x0, 0x0},
  {0x3fd, 0x37b, 0x0, 0x0},
  {0x3fe, 0x37c, 0x0, 0x0},
  {0x3ff, 0x37d, 0x0, 0x0},
  {0x400, 0x450, 0x0, 0x0},
  {0x401, 0x451, 0x0, 0x0},
  {0x402, 0x452, 0x0, 0x0},
  {0x403, 0x453, 0x0, 0x0},
  {0x404, 0x454, 0x0, 0x0},
  {0x405, 0x455, 0x0, 0x0},
  {0x406, 0x456, 0x0, 0x0},
  {0x407, 0x457, 0x0, 0x0},
  {0x408, 0x458, 0x0, 0x0},
  {0x409, 0x459, 0x0, 0x0},
  {0x40a, 0x45a, 0x0, 0x0},
  {0x40b, 0x45b, 0x0, 0x0},
  {0x40c, 0x45c, 0x0, 0x0},
  {0x40d, 0x45d, 0x0, 0x0},
  {0x40e, 0x45e, 0x0, 0x0},
  {0x40f, 0x45f, 0x0, 0x0},
  {0x410, 0x430, 0x0, 0x0},
  {0x411, 0x431, 0x0, 0x0},
  {0x412, 0x432, 0x0, 0x0},
  {0x413, 0x433, 0x0, 0x0},
  {0x414, 0x434, 0x0, 0x0},
  {0x415, 0x435, 0x0, 0x0},
  {0x416, 0x436, 0x0, 0x0},
  {0x417, 0x437, 0x0, 0x0},
  {0x418, 0x438, 0x0, 0x0},
  {0x419, 0x439, 0x0, 0x0},
  {0x41a, 0x43a, 0x0, 0x0},
  {0x41b, 0x43b, 0x0, 0x0},
  {0x41c, 0x43c, 0x0, 0x0},
  {0x41d, 0x43d, 0x0, 0x0},
  {0x41e, 0x43e, 0x0, 0x0},
  {0x41f, 0x43f, 0x0, 0x0},
  {0x420, 0x440, 0x0, 0x0},
  {0x421, 0x441, 0x0, 0x0},
  {0x422, 0x442, 0x0, 0x0},
  {0x423, 0x443, 0x0, 0x0},
  {0x424, 0x444, 0x0, 0x0},
  {0x425, 0x445, 0x0, 0x0},
  {0x426, 0x446, 0x0, 0x0},
  {0x427, 0x447, 0x0, 0x0},
  {0x428, 0x448, 0x0, 0x0},
  {0x429, 0x449, 0x0, 0x0},
  {0x42a, 0x44a, 0x0, 0x0},
  {0x42b, 0x44b, 0x0, 0x0},
  {0x42c, 0x44c, 0x0, 0x0},
  {0x42d, 0x44d, 0x0, 0x0},
  {0x42e, 0x44e, 0x0, 0x0},
  {0x42f, 0x44f, 0x0, 0x0},
  {0x460, 0x461, 0x0, 0x0},
  {0x462, 0x463, 0x0, 0x0},
  {0x464, 0x465, 0x0, 0x0},
  {0x466, 0x467, 0x0, 0x0},
  {0x468, 0x469, 0x0, 0x0},
  {0x46a, 0x46b, 0x0, 0x0},
  {0x46c, 0x46d, 0x0, 0x0},
  {0x46e, 0x46f, 0x0, 0x0},
  {0x470, 0x471, 0x0, 0x0},
  {0x472, 0x473, 0x0, 0x0},
  {0x474, 0x475, 0x0, 0x0},
  {0x476, 0x477, 0x0, 0x0},
  {0x478, 0x479, 0x0, 0x0},
  {0x47a, 0x47b, 0x0, 0x0},
  {0x47c, 0x47d, 0x0, 0x0},
  {0x47e, 0x47f, 0x0, 0x0},
  {0x480, 0x481, 0x0, 0x0},
  {0x48a, 0x48b, 0x0, 0x0},
  {0x48c, 0x48d, 0x0, 0x0},
  {0x48e, 0x48f, 0x0, 0x0},
  {0x490, 0x491, 0x0, 0x0},
  {0x492, 0x493, 0x0, 0x0},
  {0x494, 0x495, 0x0, 0x0},
  {0x496, 0x497, 0x0, 0x0},
  {0x498, 0x499, 0x0, 0x0},
  {0x49a, 0x49b, 0x0, 0x0},
  {0x49c, 0x49d, 0x0, 0x0},
  {0x49e, 0x49f, 0x0, 0x0},
  {0x4a0, 0x4a1, 0x0, 0x0},
  {0x4a2, 0x4a3, 0x0, 0x0},
  {0x4a4, 0x4a5, 0x0, 0x0},
  {0x4a6, 0x4a7, 0x0, 0x0},
  {0x4a8, 0x4a9, 0x0, 0x0},
  {0x4aa, 0x4ab, 0x0, 0x0},
  {0x4ac, 0x4ad, 0x0, 0x0},
  {0x4ae, 0x4af, 0x0, 0x0},
  {0x4b0, 0x4b1, 0x0, 0x0},
  {0x4b2, 0x4b3, 0x0, 0x0},
  {0x4b4, 0x4b5, 0x0, 0x0},
  {0x4b6, 0x4b7, 0x0, 0x0},
  {0x4b8, 0x4b9, 0x0, 0x0},
  {0x4ba, 0x4bb, 0x0, 0x0},
  {0x4bc, 0x4bd, 0x0, 0x0},
  {0x4be, 0x4bf, 0x0, 0x0},
  {0x4c0, 0x4cf, 0x0, 0x0},
  {0x4c1, 0x4c2, 0x0, 0x0},
  {0x4c3, 0x4c4, 0x0, 0x0},
  {0x4c5, 0x4c6, 0x0, 0x0},
  {0x4c7, 0x4c8, 0x0, 0x0},
  {0x4c9, 0x4ca, 0x0, 0x0},
  {0x4cb, 0x4cc, 0x0, 0x0},
  {0x4cd, 0x4ce, 0x0, 0x0},
  {0x4d0, 0x4d1, 0x0, 0x0},
  {0x4d2, 0x4d3, 0x0, 0x0},
  {0x4d4, 0x4d5, 0x0, 0x0},
  {0x4d6, 0x4d7, 0x0, 0x0},
  {0x4d8, 0x4d9, 0x0, 0x0},
  {0x4da, 0x4db, 0x0, 0x0},
  {0x4dc, 0x4dd, 0x0, 0x0},
  {0x4de, 0x4df, 0x0, 0x0},
  {0x4e0, 0x4e1, 0x0, 0x0},
  {0x4e2, 0x4e3, 0x0, 0x0},
  {0x4e4, 0x4e5, 0x0, 0x0},
  {0x4e6, 0x4e7, 0x0, 0x0},
  {0x4e8, 0x4e9, 0x0, 0x0},
  {0x4ea, 0x4eb, 0x0, 0x0},
  {0x4ec, 0x4ed, 0x0, 0x0},
  {0x4ee, 0x4ef, 0x0, 0x0},
  {0x4f0, 0x4f1, 0x0, 0x0},
  {0x4f2, 0x4f3, 0x0, 0x0},
  {0x4f4, 0x4f5, 0x0, 0x0},
  {0x4f6, 0x4f7, 0x0, 0x0},
  {0x4f8, 0x4f9, 0x0, 0x0},
  {0x4fa, 0x4fb, 0x0, 0x0},
  {0x4fc, 0x4fd, 0x0, 0x0},
  {0x4fe, 0x4ff, 0x0, 0x0},
  {0x500, 0x501, 0x0, 0x0},
  {0x502, 0x503, 0x0, 0x0},
  {0x504, 0x505, 0x0, 0x0},
  {0x506, 0x507, 0x0, 0x0},
  {0x508, 0x509, 0x0, 0x0},
  {0x50a, 0x50b, 0x0, 0x0},
  {0x50c, 0x50d, 0x0, 0x0},
  {0x50e, 0x50f, 0x0, 0x0},
  {0x510, 0x511, 0x0, 0x0},
  {0x512, 0x513, 0x0, 0x0},
  {0x514, 0x515, 0x0, 0x0},
  {0x516, 0x517, 0x0, 0x0},
  {0x518, 0x519, 0x0, 0x0},
  {0x51a, 0x51b, 0x0, 0x0},
  {0x51c, 0x51d, 0x0, 0x0},
  {0x51e, 0x51f, 0x0, 0x0},
  {0x520, 0x521, 0x0, 0x0},
  {0x522, 0x523, 0x0, 0x0},
  {0x524, 0x525, 0x0, 0x0},
  {0x526, 0x527, 0x0, 0x0},
  {0x528, 0x529, 0x0, 0x0},
  {0x52a, 0x52b, 0x0, 0x0},
  {0x52c, 0x52d, 0x0, 0x0},
  {0x52e, 0x52f, 0x0, 0x0},
  {0x531, 0x561, 0x0, 0x0},
  {0x532, 0x562, 0x0, 0x0},
  {0x533, 0x563, 0x0, 0x0},
  {0x534, 0x564, 0x0, 0x0},
  {0x535, 0x565, 0x0, 0x0},
  {0x536, 0x566, 0x0, 0x0},
  {0x537, 0x567, 0x0, 0x0},
  {0x538, 0x568, 0x0, 0x0},
  {0x539, 0x569, 0x0, 0x0},
  {0x53a, 0x56a, 0x0, 0x0},
  {0x53b, 0x56b, 0x0, 0x0},
  {0x53c, 0x56c, 0x0, 0x0},
  {0x53d, 0x56d, 0x0, 0x0},
  {0x53e, 0x56e, 0x0, 0x0},
  {0x53f, 0x56f, 0x0, 0x0},
  {0x540, 0x570, 0x0, 0x0},
  {0x541, 0x571, 0x0, 0x0},
  {0x542, 0x572, 0x0, 0x0},
  {0x543, 0x573, 0x0, 0x0},
  {0x544, 0x574, 0x0, 0x0},
  {0x545, 0x575, 0x0, 0x0},
  {0x546, 0x576, 0x0, 0x0},
  {0x547, 0x577, 0x0, 0x0},
  {0x548, 0x578, 0x0, 0x0},
  {0x549, 0x579, 0x0, 0x0},
  {0x54a, 0x57a, 0x0, 0x0},
  {0x54b, 0x57b, 0x0, 0x0},
  {0x54c, 0x57c, 0x0, 0x0},
  {0x54d, 0x57d, 0x0, 0x0},
  {0x54e, 0x57e, 0x0, 0x0},
  {0x54f, 0x57f, 0x0, 0x0},
  {0x550, 0x580, 0x0, 0x0},
  {0x551, 0x581, 0x0, 0x0},
  {0x552, 0x582, 0x0, 0x0},
  {0x553, 0x583, 0x0, 0x0},
  {0x554, 0x584, 0x0, 0x0},
  {0x555, 0x585, 0x0, 0x0},
  {0x556, 0x586, 0x0, 0x0},
  {0x10a0, 0x2d00, 0x0, 0x0},
  {0x10a1, 0x2d01, 0x0, 0x0},
  {0x10a2, 0x2d02, 0x0, 0x0},
  {0x10a3, 0x2d03, 0x0, 0x0},
  {0x10a4, 0x2d04, 0x0, 0x0},
  {0x10a5, 0x2d05, 0x0, 0x0},
  {0x10a6, 0x2d06, 0x0, 0x0},
  {0x10a7, 0x2d07, 0x0, 0x0},
  {0x10a8, 0x2d08, 0x0, 0x0},
  {0x10a9, 0x2d09, 0x0, 0x0},
  {0x10aa, 0x2d0a, 0x0, 0x0},
  {0x10ab, 0x2d0b, 0x0, 0x0},
  {0x10ac, 0x2d0c, 0x0, 0x0},
  {0x10ad, 0x2d0d, 0x0, 0x0},
  {0x10ae, 0x2d0e, 0x0, 0x0},
  {0x10af, 0x2d0f, 0x0, 0x0},
  {0x10b0, 0x2d10, 0x0, 0x0},
  {0x10b1, 0x2d11, 0x0, 0x0},
  {0x10b2, 0x2d12, 0x0, 0x0},
  {0x10b3, 0x2d13, 0x0, 0x0},
  {0x10b4, 0x2d14, 0x0, 0x0},
  {0x10b5, 0x2d15, 0x0, 0x0},
  {0x10b6, 0x2d16, 0x0, 0x0},
  {0x10b7, 0x2d17, 0x0, 0x0},
  {0x10b8, 0x2d18, 0x0, 0x0},
  {0x10b9, 0x2d19, 0x0, 0x0},
  {0x10ba, 0x2d1a, 0x0, 0x0},
  {0x10bb, 0x2d1b, 0x0, 0x0},
  {0x10bc, 0x2d1c, 0x0, 0x0},
  {0x10bd, 0x2d1d, 0x0, 0x0},
  {0x10be, 0x2d1e, 0x0, 0x0},
  {0x10bf, 0x2d1f, 0x0, 0x0},
  {0x10c0, 0x2d20, 0x0, 0x0},
  {0x10c1, 0x2d21, 0x0, 0x0},
  {0x10c2, 0x2d22, 0x0, 0x0},
  {0x10c3, 0x2d23, 0x0, 0x0},
  {0x10c4, 0x2d24, 0x0, 0x0},
  {0x10c5, 0x2d25, 0x0, 0x0},
  {0x10c7, 0x2d27, 0x0, 0x0},
  {0x10cd, 0x2d2d, 0x0, 0x0},
  {0x13a0, 0xab70, 0x0, 0x0},
  {0x13a1, 0xab71, 0x0, 0x0},
  {0x13a2, 0xab72, 0x0, 0x0},
  {0x13a3, 0xab73, 0x0, 0x0},
  {0x13a4, 0xab74, 0x0, 0x0},
  {0x13a5, 0xab75, 0x0, 0x0},
  {0x13a6, 0xab76, 0x0, 0x0},
  {0x13a7, 0xab77, 0x0, 0x0},
  {0x13a8, 0xab78, 0x0, 0x0},
  {0x13a9, 0xab79, 0x0, 0x0},
  {0x13aa, 0xab7a, 0x0, 0x0},
  {0x13ab, 0xab7b, 0x0, 0x0},
  {0x13ac, 0xab7c, 0x0, 0x0},
  {0x13ad, 0xab7d, 0x0, 0x0},
  {0x13ae, 0xab7e, 0x0, 0x0},
  {0x13af, 0xab7f, 0x0, 0x0},
  {0x13b0, 0xab80, 0x0, 0x0},
  {0x13b1, 0xab81, 0x0, 0x0},
  {0x13b2, 0xab82, 0x0, 0x0},
  {0x13b3, 0xab83, 0x0, 0x0},
  {0x13b4, 0xab84, 0x0, 0x0},
  {0x13b5, 0xab85, 0x0, 0x0},
  {0x13b6, 0xab86, 0x0, 0x0},
  {0x13b7, 0xab87, 0x0, 0x0},
  {0x13b8, 0xab88, 0x0, 0x0},
  {0x13b9, 0xab89, 0x0, 0x0},
  {0x13ba, 0xab8a, 0x0, 0x0},
  {0x13bb, 0xab8b, 0x0, 0x0},
  {0x13bc, 0xab8c, 0x0, 0x0},
  {0x13bd, 0xab8d, 0x0, 0x0},
  {0x13be, 0xab8e, 0x0, 0x0},
  {0x13bf, 0xab8f, 0x0, 0x0},
  {0x13c0, 0xab90, 0x0, 0x0},
  {0x13c1, 0xab91, 0x0, 0x0},
  {0x13c2, 0xab92, 0x0, 0x0},
  {0x13c3, 0xab93, 0x0, 0x0},
  {0x13c4, 0xab94, 0x0, 0x0},
  {0x13c5, 0xab95, 0x0, 0x0},
  {0x13c6, 0xab96, 0x0, 0x0},
  {0x13c7, 0xab97, 0x0, 0x0},
  {0x13c8, 0xab98, 0x0, 0x0},
  {0x13c9, 0xab99, 0x0, 0x0},
  {0x13ca, 0xab9a, 0x0, 0x0},
  {0x13cb, 0xab9b, 0x0, 0x0},
  {0x13cc, 0xab9c, 0x0, 0x0},
  {0x13cd, 0xab9d, 0x0, 0x0},
  {0x13ce, 0xab9e, 0x0, 0x0},
  {0x13cf, 0xab9f, 0x0, 0x0},
  {0x13d0, 0xaba0, 0x0, 0x0},
  {0x13d1, 0xaba1, 0x0, 0x0},
  {0x13d2, 0xaba2, 0x0, 0x0},
  {0x13d3, 0xaba3, 0x0, 0x0},
  {0x13d4, 0xaba4, 0x0, 0x0},
  {0x13d5, 0xaba5, 0x0, 0x0},
  {0x13d6, 0xaba6, 0x0, 0x0},
  {0x13d7, 0xaba7, 0x0, 0x0},
  {0x13d8, 0xaba8, 0x0, 0x0},
  {0x13d9, 0xaba9, 0x0, 0x0},
  {0x13da, 0xabaa, 0x0, 0x0},
  {0x13db, 0xabab, 0x0, 0x0},
  {0x13dc, 0xabac, 0x0, 0x0},
  {0x13dd, 0xabad, 0x0, 0x0},
  {0x13de, 0xabae, 0x0, 0x0},
  {0x13df, 0xabaf, 0x0, 0x0},
  {0x13e0, 0xabb0, 0x0, 0x0},
  {0x13e1, 0xabb1, 0x0, 0x0},
  {0x13e2, 0xabb2, 0x0, 0x0},
  {0x13e3, 0xabb3, 0x0, 0x0},
  {0x13e4, 0xabb4, 0x0, 0x0},
  {0x13e5, 0xabb5, 0x0, 0x0},
  {0x13e6, 0xabb6, 0x0, 0x0},
  {0x13e7, 0xabb7, 0x0, 0x0},
  {0x13e8, 0xabb8, 0x0, 0x0},
  {0x13e9, 0xabb9, 0x0, 0x0},
  {0x13ea, 0xabba, 0x0, 0x0},
  {0x13eb, 0xabbb, 0x0, 0x0},
  {0x13ec, 0xabbc, 0x0, 0x0},
  {0x13ed, 0xabbd, 0x0, 0x0},
  {0x13ee, 0xabbe, 0x0, 0x0},
  {0x13ef, 0xabbf, 0x0, 0x0},
  {0x13f0, 0x13f8, 0x0, 0x0},
  {0x13f1, 0x13f9, 0x0, 0x0},
  {0x13f2, 0x13fa, 0x0, 0x0},
  {0x13f3, 0x13fb, 0x0, 0x0},
  {0x13f4, 0x13fc, 0x0, 0x0},
  {0x13f5, 0x13fd, 0x0, 0x0},
  {0x1c89, 0x1c8a, 0x0, 0x0},
  {0x1c90, 0x10d0, 0x0, 0x0},
  {0x1c91, 0x10d1, 0x0, 0x0},
  {0x1c92, 0x10d2, 0x0, 0x0},
  {0x1c93, 0x10d3, 0x0, 0x0},
  {0x1c94, 0x10d4, 0x0, 0x0},
  {0x1c95, 0x10d5, 0x0, 0x0},
  {0x1c96, 0x10d6, 0x0, 0x0},
  {0x1c97, 0x10d7, 0x0, 0x0},
  {0x1c98, 0x10d8, 0x0, 0x0},
  {0x1c99, 0x10d9, 0x0, 0x0},
  {0x1c9a, 0x10da, 0x0, 0x0},
  {0x1c9b, 0x10db, 0x0, 0x0},
  {0x1c9c, 0x10dc, 0x0, 0x0},
  {0x1c9d, 0x10dd, 0x0, 0x0},
  {0x1c9e, 0x10de, 0x0, 0x0},
  {0x1c9f, 0x10df, 0x0, 0x0},
  {0x1ca0, 0x10e0, 0x0, 0x0},
  {0x1ca1, 0x10e1, 0x0, 0x0},
  {0x1ca2, 0x10e2, 0x0, 0x0},
  {0x1ca3, 0x10e3, 0x0, 0x0},
  {0x1ca4, 0x10e4, 0x0, 0x0},
  {0x1ca5, 0x10e5, 0x0, 0x0},
  {0x1ca6, 0x10e6, 0x0, 0x0},
  {0x1ca7, 0x10e7, 0x0, 0x0},
  {0x1ca8, 0x10e8, 0x0, 0x0},
  {0x1ca9, 0x10e9, 0x0, 0x0},
  {0x1caa, 0x10ea, 0x0, 0x0},
  {0x1cab, 0x10eb, 0x0, 0x0},
  {0x1cac, 0x10ec, 0x0, 0x0},
  {0x1cad, 0x10ed, 0x0, 0x0},
  {0x1cae, 0x10ee, 0x0, 0x0},
  {0x1caf, 0x10ef, 0x0, 0x0},
  {0x1cb0, 0x10f0, 0x0, 0x0},
  {0x1cb1, 0x10f1, 0x0, 0x0},
  {0x1cb2, 0x10f2, 0x0, 0x0},
  {0x1cb3, 0x10f3, 0x0, 0x0},
  {0x1cb4, 0x10f4, 0x0, 0x0},
  {0x1cb5, 0x10f5, 0x0, 0x0},
  {0x1cb6, 0x10f6, 0x0, 0x0},
  {0x1cb7, 0x10f7, 0x0, 0x0},
  {0x1cb8, 0x10f8, 0x0, 0x0},
  {0x1cb9, 0x10f9, 0x0, 0x0},
  {0x1cba, 0x10fa, 0x0, 0x0},
  {0x1cbd, 0x10fd, 0x0, 0x0},
  {0x1cbe, 0x10fe, 0x0, 0x0},
  {0x1cbf, 0x10ff, 0x0, 0x0},
  {0x1e00, 0x1e01, 0x0, 0x0},
  {0x1e02, 0x1e03, 0x0, 0x0},
  {0x1e04, 0x1e05, 0x0, 0x0},
  {0x1e06, 0x1e07, 0x0, 0x0},
  {0x1e08, 0x1e09, 0x0, 0x0},
  {0x1e0a, 0x1e0b, 0x0, 0x0},
  {0x1e0c, 0x1e0d, 0x0, 0x0},
  {0x1e0e, 0x1e0f, 0x0, 0x0},
  {0x1e10, 0x1e11, 0x0, 0x0},
  {0x1e12, 0x1e13, 0x0, 0x0},
  {0x1e14, 0x1e15, 0x0, 0x0},
  {0x1e16, 0x1e17, 0x0, 0x0},
  {0x1e18, 0x1e19, 0x0, 0x0},
  {0x1e1a, 0x1e1b, 0x0, 0x0},
  {0x1e1c, 0x1e1d, 0x0, 0x0},
  {0x1e1e, 0x1e1f, 0x0, 0x0},
  {0x1e20, 0x1e21, 0x0, 0x0},
  {0x1e22, 0x1e23, 0x0, 0x0},
  {0x1e24, 0x1e25, 0x0, 0x0},
  {0x1e26, 0x1e27, 0x0, 0x0},
  {0x1e28, 0x1e29, 0x0, 0x0},
  {0x1e2a, 0x1e2b, 0x0, 0x0},
  {0x1e2c, 0x1e2d, 0x0, 0x0},
  {0x1e2e, 0x1e2f, 0x0, 0x0},
  {0x1e30, 0x1e31, 0x0, 0x0},
  {0x1e32, 0x1e33, 0x0, 0x0},
  {0x1e34, 0x1e35, 0x0, 0x0},
  {0x1e36, 0x1e37, 0x0, 0x0},
  {0x1e38, 0x1e39, 0x0, 0x0},
  {0x1e3a, 0x1e3b, 0x0, 0x0},
  {0x1e3c, 0x1e3d, 0x0, 0x0},
  {0x1e3e, 0x1e3f, 0x0, 0x0},
  {0x1e40, 0x1e41, 0x0, 0x0},
  {0x1e42, 0x1e43, 0x0, 0x0},
  {0x1e44, 0x1e45, 0x0, 0x0},
  {0x1e46, 0x1e47, 0x0, 0x0},
  {0x1e48, 0x1e49, 0x0, 0x0},
  {0x1e4a, 0x1e4b, 0x0, 0x0},
  {0x1e4c, 0x1e4d, 0x0, 0x0},
  {0x1e4e, 0x1e4f, 0x0, 0x0},
  {0x1e50, 0x1e51, 0x0, 0x0},
  {0x1e52, 0x1e53, 0x0, 0x0},
  {0x1e54, 0x1e55, 0x0, 0x0},
  {0x1e56, 0x1e57, 0x0, 0x0},
  {0x1e58, 0x1e59, 0x0, 0x0},
  {0x1e5a, 0x1e5b, 0x0, 0x0},
  {0x1e5c, 0x1e5d, 0x0, 0x0},
  {0x1e5e, 0x1e5f, 0x0, 0x0},
  {0x1e60, 0x1e61, 0x0, 0x0},
  {0x1e62, 0x1e63, 0x0, 0x0},
  {0x1e64, 0x1e65, 0x0, 0x0},
  {0x1e66, 0x1e67, 0x0, 0x0},
  {0x1e68, 0x1e69, 0x0, 0x0},
  {0x1e6a, 0x1e6b, 0x0, 0x0},
  {0x1e6c, 0x1e6d, 0x0, 0x0},
  {0x1e6e, 0x1e6f, 0x0, 0x0},
  {0x1e70, 0x1e71, 0x0, 0x0},
  {0x1e72, 0x1e73, 0x0, 0x0},
  {0x1e74, 0x1e75, 0x0, 0x0},
  {0x1e76, 0x1e77, 0x0, 0x0},
  {0x1e78, 0x1e79, 0x0, 0x0},
  {0x1e7a, 0x1e7b, 0x0, 0x0},
  {0x1e7c, 0x1e7d, 0x0, 0x0},
  {0x1e7e, 0x1e7f, 0x0, 0x0},
  {0x1e80, 0x1e81, 0x0, 0x0},
  {0x1e82, 0x1e83, 0x0, 0x0},
  {0x1e84, 0x1e85, 0x0, 0x0},
  {0x1e86, 0x1e87, 0x0, 0x0},
  {0x1e88, 0x1e89, 0x0, 0x0},
  {0x1e8a, 0x1e8b, 0x0, 0x0},
  {0x1e8c, 0x1e8d, 0x0, 0x0},
  {0x1e8e, 0x1e8f, 0x0, 0x0},
  {0x1e90, 0x1e91, 0x0, 0x0},
  {0x1e92, 0x1e93, 0x0, 0x0},
  {0x1e94, 0x1e95, 0x0, 0x0},
  {0x1e9e, 0xdf, 0x0, 0x0},
  {0x1ea0, 0x1ea1, 0x0, 0x0},
  {0x1ea2, 0x1ea3, 0x0, 0x0},
  {0x1ea4, 0x1ea5, 0x0, 0x0},
  {0x1ea6, 0x1ea7, 0x0, 0x0},
  {0x1ea8, 0x1ea9, 0x0, 0x0},
  {0x1eaa, 0x1eab, 0x0, 0x0},
  {0x1eac, 0x1ead, 0x0, 0x0},
  {0x1eae, 0x1eaf, 0x0, 0x0},
  {0x1eb0, 0x1eb1, 0x0, 0x0},
  {0x1eb2, 0x1eb3, 0x0, 0x0},
  {0x1eb4, 0x1eb5, 0x0, 0x0},
  {0x1eb6, 0x1eb7, 0x0, 0x0},
  {0x1eb8, 0x1eb9, 0x0, 0x0},
  {0x1eba, 0x1ebb, 0x0, 0x0},
  {0x1ebc, 0x1ebd, 0x0, 0x0},
  {0x1ebe, 0x1ebf, 0x0, 0x0},
  {0x1ec0, 0x1ec1, 0x0, 0x0},
  {0x1ec2, 0x1ec3, 0x0, 0x0},
  {0x1ec4, 0x1ec5, 0x0, 0x0},
  {0x1ec6, 0x1ec7, 0x0, 0x0},
  {0x1ec8, 0x1ec9, 0x0, 0x0},
  {0x1eca, 0x1ecb, 0x0, 0x0},
  {0x1ecc, 0x1ecd, 0x0, 0x0},
  {0x1ece, 0x1ecf, 0x0, 0x0},
  {0x1ed0, 0x1ed1, 0x0, 0x0},
  {0x1ed2, 0x1ed3, 0x0, 0x0},
  {0x1ed4, 0x1ed5, 0x0, 0x0},
  {0x1ed6, 0x1ed7, 0x0, 0x0},
  {0x1ed8, 0x1ed9, 0x0, 0x0},
  {0x1eda, 0x1edb, 0x0, 0x0},
  {0x1edc, 0x1edd, 0x0, 0x0},
  {0x1ede, 0x1edf, 0x0, 0x0},
  {0x1ee0, 0x1ee1, 0x0, 0x0},
  {0x1ee2, 0x1ee3, 0x0, 0x0},
  {0x1ee4, 0x1ee5, 0x0, 0x0},
  {0x1ee6, 0x1ee7, 0x0, 0x0},
  {0x1ee8, 0x1ee9, 0x0, 0x0},
  {0x1eea, 0x1eeb, 0x0, 0x0},
  {0x1eec, 0x1eed, 0x0, 0x0},
  {0x1eee, 0x1eef, 0x0, 0x0},
  {0x1ef0, 0x1ef1, 0x0, 0x0},
  {0x1ef2, 0x1ef3, 0x0, 0x0},
  {0x1ef4, 0x1ef5, 0x0, 0x0},
  {0x1ef6, 0x1ef7, 0x0, 0x0},
  {0x1ef8, 0x1ef9, 0x0, 0x0},
  {0x1efa, 0x1efb, 0x0, 0x0},
  {0x1efc, 0x1efd, 0x0, 0x0},
  {0x1efe, 0x1eff, 0x0, 0x0},
  {0x1f08, 0x1f00, 0x0, 0x0},
  {0x1f09, 0x1f01, 0x0, 0x0},
  {0x1f0a, 0x1f02, 0x0, 0x0},
  {0x1f0b, 0x1f03, 0x0, 0x0},
  {0x1f0c, 0x1f04, 0x0, 0x0},
  {0x1f0d, 0x1f05, 0x0, 0x0},
  {0x1f0e, 0x1f06, 0x0, 0x0},
  {0x1f0f, 0x1f07, 0x0, 0x0},
  {0x1f18, 0x1f10, 0x0, 0x0},
  {0x1f19, 0x1f11, 0x0, 0x0},
  {0x1f1a, 0x1f12, 0x0, 0x0},
  {0x1f1b, 0x1f13, 0x0, 0x0},
  {0x1f1c, 0x1f14, 0x0, 0x0},
  {0x1f1d, 0x1f15, 0x0, 0x0},
  {0x1f28, 0x1f20, 0x0, 0x0},
  {0x1f29, 0x1f21, 0x0, 0x0},
  {0x1f2a, 0x1f22, 0x0, 0x0},
  {0x1f2b, 0x1f23, 0x0, 0x0},
  {0x1f2c, 0x1f24, 0x0, 0x0},
  {0x1f2d, 0x1f25, 0x0, 0x0},
  {0x1f2e, 0x1f26, 0x0, 0x0},
  {0x1f2f, 0x1f27, 0x0, 0x0},
  {0x1f38, 0x1f30, 0x0, 0x0},
  {0x1f39, 0x1f31, 0x0, 0x0},
  {0x1f3a, 0x1f32, 0x0, 0x0},
  {0x1f3b, 0x1f33, 0x0, 0x0},
  {0x1f3c, 0x1f34, 0x0, 0x0},
  {0x1f3d, 0x1f35, 0x0, 0x0},
  {0x1f3e, 0x1f36, 0x0, 0x0},
  {0x1f3f, 0x1f37, 0x0, 0x0},
  {0x1f48, 0x1f40, 0x0, 0x0},
  {0x1f49, 0x1f41, 0x0, 0x0},
  {0x1f4a, 0x1f42, 0x0, 0x0},
  {0x1f4b, 0x1f43, 0x0, 0x0},
  {0x1f4c, 0x1f44, 0x0, 0x0},
  {0x1f4d, 0x1f45, 0x0, 0x0},
  {0x1f59, 0x1f51, 0x0, 0x0},
  {0x1f5b, 0x1f53, 0x0, 0x0},
  {0x1f5d, 0x1f55, 0x0, 0x0},
  {0x1f5f, 0x1f57, 0x0, 0x0},
  {0x1f68, 0x1f60, 0x0, 0x0},
  {0x1f69, 0x1f61, 0x0, 0x0},
  {0x1f6a, 0x1f62, 0x0, 0x0},
  {0x1f6b, 0x1f63, 0x0, 0x0},
  {0x1f6c, 0x1f64, 0x0, 0x0},
  {0x1f6d, 0x1f65, 0x0, 0x0},
  {0x1f6e, 0x1f66, 0x0, 0x0},
  {0x1f6f, 0x1f67, 0x0, 0x0},
  {0x1f88, 0x1f80, 0x0, 0x0},
  {0x1f89, 0x1f81, 0x0, 0x0},
  {0x1f8a, 0x1f82, 0x0, 0x0},
  {0x1f8b, 0x1f83, 0x0, 0x0},
  {0x1f8c, 0x1f84, 0x0, 0x0},
  {0x1f8d, 0x1f85, 0x0, 0x0},
  {0x1f8e, 0x1f86, 0x0, 0x0},
  {0x1f8f, 0x1f87, 0x0, 0x0},
  {0x1f98, 0x1f90, 0x0, 0x0},
  {0x1f99, 0x1f91, 0x0, 0x0},
  {0x1f9a, 0x1f92, 0x0, 0x0},
  {0x1f9b, 0x1f93, 0x0, 0x0},
  {0x1f9c, 0x1f94, 0x0, 0x0},
  {0x1f9d, 0x1f95, 0x0, 0x0},
  {0x1f9e, 0x1f96, 0x0, 0x0},
  {0x1f9f, 0x1f97, 0x0, 0x0},
  {0x1fa8, 0x1fa0, 0x0, 0x0},
  {0x1fa9, 0x1fa1, 0x0, 0x0},
  {0x1faa, 0x1fa2, 0x0, 0x0},
  {0x1fab, 0x1fa3, 0x0, 0x0},
  {0x1fac, 0x1fa4, 0x0, 0x0},
  {0x1fad, 0x1fa5, 0x0, 0x0},
  {0x1fae, 0x1fa6, 0x0, 0x0},
  {0x1faf, 0x1fa7, 0x0, 0x0},
  {0x1fb8, 0x1fb0, 0x0, 0x0},
  {0x1fb9, 0x1fb1, 0x0, 0x0},
  {0x1fba, 0x1f70, 0x0, 0x0},
  {0x1fbb, 0x1f71, 0x0, 0x0},
  {0x1fbc, 0x1fb3, 0x0, 0x0},
  {0x1fc8, 0x1f72, 0x0, 0x0},
  {0x1fc9, 0x1f73, 0x0, 0x0},
  {0x1fca, 0x1f74, 0x0, 0x0},
  {0x1fcb, 0x1f75, 0x0, 0x0},
  {0x1fcc, 0x1fc3, 0x0, 0x0},
  {0x1fd8, 0x1fd0, 0x0, 0x0},
  {0x1fd9, 0x1fd1, 0x0, 0x0},
  {0x1fda, 0x1f76, 0x0, 0x0},
  {0x1fdb, 0x1f77, 0x0, 0x0},
  {0x1fe8, 0x1fe0, 0x0, 0x0},
  {0x1fe9, 0x1fe1, 0x0, 0x0},
  {0x1fea, 0x1f7a, 0x0, 0x0},
  {0x1feb, 0x1f7b, 0x0, 0x0},
  {0x1fec, 0x1fe5, 0x0, 0x0},
  {0x1ff8, 0x1f78, 0x0, 0x0},
  {0x1ff9, 0x1f79, 0x0, 0x0},
  {0x1ffa, 0x1f7c, 0x0, 0x0},
  {0x1ffb, 0x1f7d, 0x0, 0x0},
  {0x1ffc, 0x1ff3, 0x0, 0x0},
  {0x2126, 0x3c9, 0x0, 0x0},
  {0x212a, 0x6b, 0x0, 0x0},
  {0x212b, 0xe5, 0x0, 0x0},
  {0x2132, 0x214e, 0x0, 0x0},
  {0x2160, 0x2170, 0x0, 0x0},
  {0x2161, 0x2171, 0x0, 0x0},
  {0x2162, 0x2172, 0x0, 0x0},
  {0x2163, 0x2173, 0x0, 0x0},
  {0x2164, 0x2174, 0x0, 0x0},
  {0x2165, 0x2175, 0x0, 0x0},
  {0x2166, 0x2176, 0x0, 0x0},
  {0x2167, 0x2177, 0x0, 0x0},
  {0x2168, 0x2178, 0x0, 0x0},
  {0x2169, 0x2179, 0x0, 0x0},
  {0x216a, 0x217a, 0x0, 0x0},
  {0x216b, 0x217b, 0x0, 0x0},
  {0x216c, 0x217c, 0x0, 0x0},
  {0x216d, 0x217d, 0x0, 0x0},
  {0x216e, 0x217e, 0x0, 0x0},
  {0x216f, 0x217f, 0x0, 0x0},
  {0x2183, 0x2184, 0x0, 0x0},
  {0x24b6, 0x24d0, 0x0, 0x0},
  {0x24b7, 0x24d1, 0x0, 0x0},
  {0x24b8, 0x24d2, 0x0, 0x0},
  {0x24b9, 0x24d3, 0x0, 0x0},
  {0x24ba, 0x24d4, 0x0, 0x0},
  {0x24bb, 0x24d5, 0x0, 0x0},
  {0x24bc, 0x24d6, 0x0, 0x0},
  {0x24bd, 0x24d7, 0x0, 0x0},
  {0x24be, 0x24d8, 0x0, 0x0},
  {0x24bf, 0x24d9, 0x0, 0x0},
  {0x24c0, 0x24da, 0x0, 0x0},
  {0x24c1, 0x24db, 0x0, 0x0},
  {0x24c2, 0x24dc, 0x0, 0x0},
  {0x24c3, 0x24dd, 0x0, 0x0},
  {0x24c4, 0x24de, 0x0, 0x0},
  {0x24c5, 0x24df, 0x0, 0x0},
  {0x24c6, 0x24e0, 0x0, 0x0},
  {0x24c7, 0x24e1, 0x0, 0x0},
  {0x24c8, 0x24e2, 0x0, 0x0},
  {0x24c9, 0x24e3, 0x0, 0x0},
  {0x24ca, 0x24e4, 0x0, 0x0},
  {0x24cb, 0x24e5, 0x0, 0x0},
  {0x24cc, 0x24e6, 0x0, 0x0},
  {0x24cd, 0x24e7, 0x0, 0x0},
  {0x24ce, 0x24e8, 0x0, 0x0},
  {0x24cf, 0x24e9, 0x0, 0x0},
  {0x2c00, 0x2c30, 0x0, 0x0},
  {0x2c01, 0x2c31, 0x0, 0x0},
  {0x2c02, 0x2c32, 0x0, 0x0},
  {0x2c03, 0x2c33, 0x0, 0x0},
  {0x2c04, 0x2c34, 0x0, 0x0},
  {0x2c05, 0x2c35, 0x0, 0x0},
  {0x2c06, 0x2c36, 0x0, 0x0},
  {0x2c07, 0x2c37, 0x0, 0x0},
  {0x2c08, 0x2c38, 0x0, 0x0},
  {0x2c09, 0x2c39, 0x0, 0x0},
  {0x2c0a, 0x2c3a, 0x0, 0x0},
  {0x2c0b, 0x2c3b, 0x0, 0x0},
  {0x2c0c, 0x2c3c, 0x0, 0x0},
  {0x2c0d, 0x2c3d, 0x0, 0x0},
  {0x2c0e, 0x2c3e, 0x0, 0x0},
  {0x2c0f, 0x2c3f, 0x0, 0x0},
  {0x2c10, 0x2c40, 0x0, 0x0},
  {0x2c11, 0x2c41, 0x0, 0x0},
  {0x2c12, 0x2c42, 0x0, 0x0},
  {0x2c13, 0x2c43, 0x0, 0x0},
  {0x2c14, 0x2c44, 0x0, 0x0},
  {0x2c15, 0x2c45, 0x0, 0x0},
  {0x2c16, 0x2c46, 0x0, 0x0},
  {0x2c17, 0x2c47, 0x0, 0x0},
  {0x2c18, 0x2c48, 0x0, 0x0},
  {0x2c19, 0x2c49, 0x0, 0x0},
  {0x2c1a, 0x2c4a, 0x0, 0x0},
  {0x2c1b, 0x2c4b, 0x0, 0x0},
  {0x2c1c, 0x2c4c, 0x0, 0x0},
  {0x2c1d, 0x2c4d, 0x0, 0x0},
  {0x2c1e, 0x2c4e, 0x0, 0x0},
  {0x2c1f, 0x2c4f, 0x0, 0x0},
  {0x2c20, 0x2c50, 0x0, 0x0},
  {0x2c21, 0x2c51, 0x0, 0x0},
  {0x2c22, 0x2c52, 0x0, 0x0},
  {0x2c23, 0x2c53, 0x0, 0x0},
  {0x2c24, 0x2c54, 0x0, 0x0},
  {0x2c25, 0x2c55, 0x0, 0x0},
  {0x2c26, 0x2c56, 0x0, 0x0},
  {0x2c27, 0x2c57, 0x0, 0x0},
  {0x2c28, 0x2c58, 0x0, 0x0},
  {0x2c29, 0x2c59, 0x0, 0x0},
  {0x2c2a, 0x2c5a, 0x0, 0x0},
  {0x2c2b, 0x2c5b, 0x0, 0x0},
  {0x2c2c, 0x2c5c, 0x0, 0x0},
  {0x2c2d, 0x2c5d, 0x0, 0x0},
  {0x2c2e, 0x2c5e, 0x0, 0x0},
  {0x2c2f, 0x2c5f, 0x0, 0x0},
  {0x2c60, 0x2c61, 0x0, 0x0},
  {0x2c62, 0x26b, 0x0, 0x0},
  {0x2c63, 0x1d7d, 0x0, 0x0},
  {0x2c64, 0x27d, 0x0, 0x0},
  {0x2c67, 0x2c68, 0x0, 0x0},
  {0x2c69, 0x2c6a, 0x0, 0x0},
  {0x2c6b, 0x2c6c, 0x0, 0x0},
  {0x2c6d, 0x251, 0x0, 0x0},
  {0x2c6e, 0x271, 0x0, 0x0},
  {0x2c6f, 0x250, 0x0, 0x0},
  {0x2c70, 0x252, 0x0, 0x0},
  {0x2c72, 0x2c73, 0x0, 0x0},
  {0x2c75, 0x2c76, 0x0, 0x0},
  {0x2c7e, 0x23f, 0x0, 0x0},
  {0x2c7f, 0x240, 0x0, 0x0},
  {0x2c80, 0x2c81, 0x0, 0x0},
  {0x2c82, 0x2c83, 0x0, 0x0},
  {0x2c84, 0x2c85, 0x0, 0x0},
  {0x2c86, 0x2c87, 0x0, 0x0},
  {0x2c88, 0x2c89, 0x0, 0x0},
  {0x2c8a, 0x2c8b, 0x0, 0x0},
  {0x2c8c, 0x2c8d, 0x0, 0x0},
  {0x2c8e, 0x2c8f, 0x0, 0x0},
  {0x2c90, 0x2c91, 0x0, 0x0},
  {0x2c92, 0x2c93, 0x0, 0x0},
  {0x2c94, 0x2c95, 0x0, 0x0},
  {0x2c96, 0x2c97, 0x0, 0x0},
  {0x2c98, 0x2c99, 0x0, 0x0},
  {0x2c9a, 0x2c9b, 0x0, 0x0},
  {0x2c9c, 0x2c9d, 0x0, 0x0},
  {0x2c9e, 0x2c9f, 0x0, 0x0},
  {0x2ca0, 0x2ca1, 0x0, 0x0},
  {0x2ca2, 0x2ca3, 0x0, 0x0},
  {0x2ca4, 0x2ca5, 0x0, 0x0},
  {0x2ca6, 0x2ca7, 0x0, 0x0},
  {0x2ca8, 0x2ca9, 0x0, 0x0},
  {0x2caa, 0x2cab, 0x0, 0x0},
  {0x2cac, 0x2cad, 0x0, 0x0},
  {0x2cae, 0x2caf, 0x0, 0x0},
  {0x2cb0, 0x2cb1, 0x0, 0x0},
  {0x2cb2, 0x2cb3, 0x0, 0x0},
  {0x2cb4, 0x2cb5, 0x0, 0x0},
  {0x2cb6, 0x2cb7, 0x0, 0x0},
  {0x2cb8, 0x2cb9, 0x0, 0x0},
  {0x2cba, 0x2cbb, 0x0, 0x0},
  {0x2cbc, 0x2cbd, 0x0, 0x0},
  {0x2cbe, 0x2cbf, 0x0, 0x0},
  {0x2cc0, 0x2cc1, 0x0, 0x0},
  {0x2cc2, 0x2cc3, 0x0, 0x0},
  {0x2cc4, 0x2cc5, 0x0, 0x0},
  {0x2cc6, 0x2cc7, 0x0, 0x0},
  {0x2cc8, 0x2cc9, 0x0, 0x0},
  {0x2cca, 0x2ccb, 0x0, 0x0},
  {0x2ccc, 0x2ccd, 0x0, 0x0},
  {0x2cce, 0x2ccf, 0x0, 0x0},
  {0x2cd0, 0x2cd1, 0x0, 0x0},
  {0x2cd2, 0x2cd3, 0x0, 0x0},
  {0x2cd4, 0x2cd5, 0x0, 0x0},
  {0x2cd6, 0x2cd7, 0x0, 0x0},
  {0x2cd8, 0x2cd9, 0x0, 0x0},
  {0x2cda, 0x2cdb, 0x0, 0x0},
  {0x2cdc, 0x2cdd, 0x0, 0x0},
  {0x2cde, 0x2cdf, 0x0, 0x0},
  {0x2ce0, 0x2ce1, 0x0, 0x0},
  {0x2ce2, 0x2ce3, 0x0, 0x0},
  {0x2ceb, 0x2cec, 0x0, 0x0},
  {0x2ced, 0x2cee, 0x0, 0x0},
  {0x2cf2, 0x2cf3, 0x0, 0x0},
  {0xa640, 0xa641, 0x0, 0x0},
  {0xa642, 0xa643, 0x0, 0x0},
  {0xa644, 0xa645, 0x0, 0x0},
  {0xa646, 0xa647, 0x0, 0x0},
  {0xa648, 0xa649, 0x0, 0x0},
  {0xa64a, 0xa64b, 0x0, 0x0},
  {0xa64c, 0xa64d, 0x0, 0x0},
  {0xa64e, 0xa64f, 0x0, 0x0},
  {0xa650, 0xa651, 0x0, 0x0},
  {0xa652, 0xa653, 0x0, 0x0},
  {0xa654, 0xa655, 0x0, 0x0},
  {0xa656, 0xa657, 0x0, 0x0},
  {0xa658, 0xa659, 0x0, 0x0},
  {0xa65a, 0xa65b, 0x0, 0x0},
  {0xa65c, 0xa65d, 0x0, 0x0},
  {0xa65e, 0xa65f, 0x0, 0x0},
  {0xa660, 0xa661, 0x0, 0x0},
  {0xa662, 0xa663, 0x0, 0x0},
  {0xa664, 0xa665, 0x0, 0x0},
  {0xa666, 0xa667, 0x0, 0x0},
  {0xa668, 0xa669, 0x0, 0x0},
  {0xa66a, 0xa66b, 0x0, 0x0},
  {0xa66c, 0xa66d, 0x0, 0x0},
  {0xa680, 0xa681, 0x0, 0x0},
  {0xa682, 0xa683, 0x0, 0x0},
  {0xa684, 0xa685, 0x0, 0x0},
  {0xa686, 0xa687, 0x0, 0x0},
  {0xa688, 0xa689, 0x0, 0x0},
  {0xa68a, 0xa68b, 0x0, 0x0},
  {0xa68c, 0xa68d, 0x0, 0x0},
  {0xa68e, 0xa68f, 0x0, 0x0},
  {0xa690, 0xa691, 0x0, 0x0},
  {0xa692, 0xa693, 0x0, 0x0},
  {0xa694, 0xa695, 0x0, 0x0},
  {0xa696, 0xa697, 0x0, 0x0},
  {0xa698, 0xa699, 0x0, 0x0},
  {0xa69a, 0xa69b, 0x0, 0x0},
  {0xa722, 0xa723, 0x0, 0x0},
  {0xa724, 0xa725, 0x0, 0x0},
  {0xa726, 0xa727, 0x0, 0x0},
  {0xa728, 0xa729, 0x0, 0x0},
  {0xa72a, 0xa72b, 0x0, 0x0},
  {0xa72c, 0xa72d, 0x0, 0x0},
  {0xa72e, 0xa72f, 0x0, 0x0},
  {0xa732, 0xa733, 0x0, 0x0},
  {0xa734, 0xa735, 0x0, 0x0},
  {0xa736, 0xa737, 0x0, 0x0},
  {0xa738, 0xa739, 0x0, 0x0},
  {0xa73a, 0xa73b, 0x0, 0x0},
  {0xa73c, 0xa73d, 0x0, 0x0},
  {0xa73e, 0xa73f, 0x0, 0x0},
  {0xa740, 0xa741, 0x0, 0x0},
  {0xa742, 0xa743, 0x0, 0x0},
  {0xa744, 0xa745, 0x0, 0x0},
  {0xa746, 0xa747, 0x0, 0x0},
  {0xa748, 0xa749, 0x0, 0x0},
  {0xa74a, 0xa74b, 0x0, 0x0},
  {0xa74c, 0xa74d, 0x0, 0x0},
  {0xa74e, 0xa74f, 0x0, 0x0},
  {0xa750, 0xa751, 0x0, 0x0},
  {0xa752, 0xa753, 0x0, 0x0},
  {0xa754, 0xa755, 0x0, 0x0},
  {0xa756, 0xa757, 0x0, 0x0},
  {0xa758, 0xa759, 0x0, 0x0},
  {0xa75a, 0xa75b, 0x0, 0x0},
  {0xa75c, 0xa75d, 0x0, 0x0},
  {0xa75e, 0xa75f, 0x0, 0x0},
  {0xa760, 0xa761, 0x0, 0x0},
  {0xa762, 0xa763, 0x0, 0x0},
  {0xa764, 0xa765, 0x0, 0x0},
  {0xa766, 0xa767, 0x0, 0x0},
  {0xa768, 0xa769, 0x0, 0x0},
  {0xa76a, 0xa76b, 0x0, 0x0},
  {0xa76c, 0xa76d, 0x0, 0x0},
  {0xa76e, 0xa76f, 0x0, 0x0},
  {0xa779, 0xa77a, 0x0, 0x0},
  {0xa77b, 0xa77c, 0x0, 0x0},
  {0xa77d, 0x1d79, 0x0, 0x0},
  {0xa77e, 0xa77f, 0x0, 0x0},
  {0xa780, 0xa781, 0x0, 0x0},
  {0xa782, 0xa783, 0x0, 0x0},
  {0xa784, 0xa785, 0x0, 0x0},
  {0xa786, 0xa787, 0x0, 0x0},
  {0xa78b, 0xa78c, 0x0, 0x0},
  {0xa78d, 0x265, 0x0, 0x0},
  {0xa790, 0xa791, 0x0, 0x0},
  {0xa792, 0xa793, 0x0, 0x0},
  {0xa796, 0xa797, 0x0, 0x0},
  {0xa798, 0xa799, 0x0, 0x0},
  {0xa79a, 0xa79b, 0x0, 0x0},
  {0xa79c, 0xa79d, 0x0, 0x0},
  {0xa79e, 0xa79f, 0x0, 0x0},
  {0xa7a0, 0xa7a1, 0x0, 0x0},
  {0xa7a2, 0xa7a3, 0x0, 0x0},
  {0xa7a4, 0xa7a5, 0x0, 0x0},
  {0xa7a6, 0xa7a7, 0x0, 0x0},
  {0xa7a8, 0xa7a9, 0x0, 0x0},
  {0xa7aa, 0x266, 0x0, 0x0},
  {0xa7ab, 0x25c, 0x0, 0x0},
  {0xa7ac, 0x261, 0x0, 0x0},
  {0xa7ad, 0x26c, 0x0, 0x0},
  {0xa7ae, 0x26a, 0x0, 0x0},
  {0xa7b0, 0x29e, 0x0, 0x0},
  {0xa7b1, 0x287, 0x0, 0x0},
  {0xa7b2, 0x29d, 0x0, 0x0},
  {0xa7b3, 0xab53, 0x0, 0x0},
  {0xa7b4, 0xa7b5, 0x0, 0x0},
  {0xa7b6, 0xa7b7, 0x0, 0x0},
  {0xa7b8, 0xa7b9, 0x0, 0x0},
  {0xa7ba, 0xa7bb, 0x0, 0x0},
  {0xa7bc, 0xa7bd, 0x0, 0x0},
  {0xa7be, 0xa7bf, 0x0, 0x0},
  {0xa7c0, 0xa7c1, 0x0, 0x0},
  {0xa7c2, 0xa7c3, 0x0, 0x0},
  {0xa7c4, 0xa794, 0x0, 0x0},
  {0xa7c5, 0x282, 0x0, 0x0},
  {0xa7c6, 0x1d8e, 0x0, 0x0},
  {0xa7c7, 0xa7c8, 0x0, 0x0},
  {0xa7c9, 0xa7ca, 0x0, 0x0},
  {0xa7cb, 0x264, 0x0, 0x0},
  {0xa7cc, 0xa7cd, 0x0, 0x0},
  {0xa7ce, 0xa7cf, 0x0, 0x0},
  {0xa7d0, 0xa7d1, 0x0, 0x0},
  {0xa7d2, 0xa7d3, 0x0, 0x0},
  {0xa7d4, 0xa7d5, 0x0, 0x0},
  {0xa7d6, 0xa7d7, 0x0, 0x0},
  {0xa7d8, 0xa7d9, 0x0, 0x0},
  {0xa7da, 0xa7db, 0x0, 0x0},
  {0xa7dc, 0x19b, 0x0, 0x0},
  {0xa7f5, 0xa7f6, 0x0, 0x0},
  {0xff21, 0xff41, 0x0, 0x0},
  {0xff22, 0xff42, 0x0, 0x0},
  {0xff23, 0xff43, 0x0, 0x0},
  {0xff24, 0xff44, 0x0, 0x0},
  {0xff25, 0xff45, 0x0, 0x0},
  {0xff26, 0xff46, 0x0, 0x0},
  {0xff27, 0xff47, 0x0, 0x0},
  {0xff28, 0xff48, 0x0, 0x0},
  {0xff29, 0xff49, 0x0, 0x0},
  {0xff2a, 0xff4a, 0x0, 0x0},
  {0xff2b, 0xff4b, 0x0, 0x0},
  {0xff2c, 0xff4c, 0x0, 0x0},
  {0xff2d, 0xff4d, 0x0, 0x0},
  {0xff2e, 0xff4e, 0x0, 0x0},
  {0xff2f, 0xff4f, 0x0, 0x0},
  {0xff30, 0xff50, 0x0, 0x0},
  {0xff31, 0xff51, 0x0, 0x0},
  {0xff32, 0xff52, 0x0, 0x0},
  {0xff33, 0xff53, 0x0, 0x0},
  {0xff34, 0xff54, 0x0, 0x0},
  {0xff35, 0xff55, 0x0, 0x0},
  {0xff36, 0xff56, 0x0, 0x0},
  {0xff37, 0xff57, 0x0, 0x0},
  {0xff38, 0xff58, 0x0, 0x0},
  {0xff39, 0xff59, 0x0, 0x0},
  {0xff3a, 0xff5a, 0x0, 0x0},
  {0x10400, 0x10428, 0x0, 0x0},
  {0x10401, 0x10429, 0x0, 0x0},
  {0x10402, 0x1042a, 0x0, 0x0},
  {0x10403, 0x1042b, 0x0, 0x0},
  {0x10404, 0x1042c, 0x0, 0x0},
  {0x10405, 0x1042d, 0x0, 0x0},
  {0x10406, 0x1042e, 0x0, 0x0},
  {0x10407, 0x1042f, 0x0, 0x0},
  {0x10408, 0x10430, 0x0, 0x0},
  {0x10409, 0x10431, 0x0, 0x0},
  {0x1040a, 0x10432, 0x0, 0x0},
  {0x1040b, 0x10433, 0x0, 0x0},
  {0x1040c, 0x10434, 0x0, 0x0},
  {0x1040d, 0x10435, 0x0, 0x0},
  {0x1040e, 0x10436, 0x0, 0x0},
  {0x1040f, 0x10437, 0x0, 0x0},
  {0x10410, 0x10438, 0x0, 0x0},
  {0x10411, 0x10439, 0x0, 0x0},
  {0x10412, 0x1043a, 0x0, 0x0},
  {0x10413, 0x1043b, 0x0, 0x0},
  {0x10414, 0x1043c, 0x0, 0x0},
  {0x10415, 0x1043d, 0x0, 0x0},
  {0x10416, 0x1043e, 0x0, 0x0},
  {0x10417, 0x1043f, 0x0, 0x0},
  {0x10418, 0x10440, 0x0, 0x0},
  {0x10419, 0x10441, 0x0, 0x0},
  {0x1041a, 0x10442, 0x0, 0x0},
  {0x1041b, 0x10443, 0x0, 0x0},
  {0x1041c, 0x10444, 0x0, 0x0},
  {0x1041d, 0x10445, 0x0, 0x0},
  {0x1041e, 0x10446, 0x0, 0x0},
  {0x1041f, 0x10447, 0x0, 0x0},
  {0x10420, 0x10448, 0x0, 0x0},
  {0x10421, 0x10449, 0x0, 0x0},
  {0x10422, 0x1044a, 0x0, 0x0},
  {0x10423, 0x1044b, 0x0, 0x0},
  {0x10424, 0x1044c, 0x0, 0x0},
  {0x10425, 0x1044d, 0x0, 0x0},
  {0x10426, 0x1044e, 0x0, 0x0},
  {0x10427, 0x1044f, 0x0, 0x0},
  {0x104b0, 0x104d8, 0x0, 0x0},
  {0x104b1, 0x104d9, 0x0, 0x0},
  {0x104b2, 0x104da, 0x0, 0x0},
  {0x104b3, 0x104db, 0x0, 0x0},
  {0x104b4, 0x104dc, 0x0, 0x0},
  {0x104b5, 0x104dd, 0x0, 0x0},
  {0x104b6, 0x104de, 0x0, 0x0},
  {0x104b7, 0x104df, 0x0, 0x0},
  {0x104b8, 0x104e0, 0x0, 0x0},
  {0x104b9, 0x104e1, 0x0, 0x0},
  {0x104ba, 0x104e2, 0x0, 0x0},
  {0x104bb, 0x104e3, 0x0, 0x0},
  {0x104bc, 0x104e4, 0x0, 0x0},
  {0x104bd, 0x104e5, 0x0, 0x0},
  {0x104be, 0x104e6, 0x0, 0x0},
  {0x104bf, 0x104e7, 0x0, 0x0},
  {0x104c0, 0x104e8, 0x0, 0x0},
  {0x104c1, 0x104e9, 0x0, 0x0},
  {0x104c2, 0x104ea, 0x0, 0x0},
  {0x104c3, 0x104eb, 0x0, 0x0},
  {0x104c4, 0x104ec, 0x0, 0x0},
  {0x104c5, 0x104ed, 0x0, 0x0},
  {0x104c6, 0x104ee, 0x0, 0x0},
  {0x104c7, 0x104ef, 0x0, 0x0},
  {0x104c8, 0x104f0, 0x0, 0x0},
  {0x104c9, 0x104f1, 0x0, 0x0},
  {0x104ca, 0x104f2, 0x0, 0x0},
  {0x104cb, 0x104f3, 0x0, 0x0},
  {0x104cc, 0x104f4, 0x0, 0x0},
  {0x104cd, 0x104f5, 0x0, 0x0},
  {0x104ce, 0x104f6, 0x0, 0x0},
  {0x104cf, 0x104f7, 0x0, 0x0},
  {0x104d0, 0x104f8, 0x0, 0x0},
  {0x104d1, 0x104f9, 0x0, 0x0},
  {0x104d2, 0x104fa, 0x0, 0x0},
  {0x104d3, 0x104fb, 0x0, 0x0},
  {0x10570, 0x10597, 0x0, 0x0},
  {0x10571, 0x10598, 0x0, 0x0},
  {0x10572, 0x10599, 0x0, 0x0},
  {0x10573, 0x1059a, 0x0, 0x0},
  {0x10574, 0x1059b, 0x0, 0x0},
  {0x10575, 0x1059c, 0x0, 0x0},
  {0x10576, 0x1059d, 0x0, 0x0},
  {0x10577, 0x1059e, 0x0, 0x0},
  {0x10578, 0x1059f, 0x0, 0x0},
  {0x10579, 0x105a0, 0x0, 0x0},
  {0x1057a, 0x105a1, 0x0, 0x0},
  {0x1057c, 0x105a3, 0x0, 0x0},
  {0x1057d, 0x105a4, 0x0, 0x0},
  {0x1057e, 0x105a5, 0x0, 0x0},
  {0x1057f, 0x105a6, 0x0, 0x0},
  {0x10580, 0x105a7, 0x0, 0x0},
  {0x10581, 0x105a8, 0x0, 0x0},
  {0x10582, 0x105a9, 0x0, 0x0},
  {0x10583, 0x105aa, 0x0, 0x0},
  {0x10584, 0x105ab, 0x0, 0x0},
  {0x10585, 0x105ac, 0x0, 0x0},
  {0x10586, 0x105ad, 0x0, 0x0},
  {0x10587, 0x105ae, 0x0, 0x0},
  {0x10588, 0x105af, 0x0, 0x0},
  {0x10589, 0x105b0, 0x0, 0x0},
  {0x1058a, 0x105b1, 0x0, 0x0},
  {0x1058c, 0x105b3, 0x0, 0x0},
  {0x1058d, 0x105b4, 0x0, 0x0},
  {0x1058e, 0x105b5, 0x0, 0x0},
  {0x1058f, 0x105b6, 0x0, 0x0},
  {0x10590, 0x105b7, 0x0, 0x0},
  {0x10591, 0x105b8, 0x0, 0x0},
  {0x10592, 0x105b9, 0x0, 0x0},
  {0x10594, 0x105bb, 0x0, 0x0},
  {0x10595, 0x105bc, 0x0, 0x0},
  {0x10c80, 0x10cc0, 0x0, 0x0},
  {0x10c81, 0x10cc1, 0x0, 0x0},
  {0x10c82, 0x10cc2, 0x0, 0x0},
  {0x10c83, 0x10cc3, 0x0, 0x0},
  {0x10c84, 0x10cc4, 0x0, 0x0},
  {0x10c85, 0x10cc5, 0x0, 0x0},
  {0x10c86, 0x10cc6, 0x0, 0x0},
  {0x10c87, 0x10cc7, 0x0, 0x0},
  {0x10c88, 0x10cc8, 0x0, 0x0},
  {0x10c89, 0x10cc9, 0x0, 0x0},
  {0x10c8a, 0x10cca, 0x0, 0x0},
  {0x10c8b, 0x10ccb, 0x0, 0x0},
  {0x10c8c, 0x10ccc, 0x0, 0x0},
  {0x10c8d, 0x10ccd, 0x0, 0x0},
  {0x10c8e, 0x10cce, 0x0, 0x0},
  {0x10c8f, 0x10ccf, 0x0, 0x0},
  {0x10c90, 0x10cd0, 0x0, 0x0},
  {0x10c91, 0x10cd1, 0x0, 0x0},
  {0x10c92, 0x10cd2, 0x0, 0x0},
  {0x10c93, 0x10cd3, 0x0, 0x0},
  {0x10c94, 0x10cd4, 0x0, 0x0},
  {0x10c95, 0x10cd5, 0x0, 0x0},
  {0x10c96, 0x10cd6, 0x0, 0x0},
  {0x10c97, 0x10cd7, 0x0, 0x0},
  {0x10c98, 0x10cd8, 0x0, 0x0},
  {0x10c99, 0x10cd9, 0x0, 0x0},
  {0x10c9a, 0x10cda, 0x0, 0x0},
  {0x10c9b, 0x10cdb, 0x0, 0x0},
  {0x10c9c, 0x10cdc, 0x0, 0x0},
  {0x10c9d, 0x10cdd, 0x0, 0x0},
  {0x10c9e, 0x10cde, 0x0, 0x0},
  {0x10c9f, 0x10cdf, 0x0, 0x0},
  {0x10ca0, 0x10ce0, 0x0, 0x0},
  {0x10ca1, 0x10ce1, 0x0, 0x0},
  {0x10ca2, 0x10ce2, 0x0, 0x0},
  {0x10ca3, 0x10ce3, 0x0, 0x0},
  {0x10ca4, 0x10ce4, 0x0, 0x0},
  {0x10ca5, 0x10ce5, 0x0, 0x0},
  {0x10ca6, 0x10ce6, 0x0, 0x0},
  {0x10ca7, 0x10ce7, 0x0, 0x0},
  {0x10ca8, 0x10ce8, 0x0, 0x0},
  {0x10ca9, 0x10ce9, 0x0, 0x0},
  {0x10caa, 0x10cea, 0x0, 0x0},
  {0x10cab, 0x10ceb, 0x0, 0x0},
  {0x10cac, 0x10cec, 0x0, 0x0},
  {0x10cad, 0x10ced, 0x0, 0x0},
  {0x10cae, 0x10cee, 0x0, 0x0},
  {0x10caf, 0x10cef, 0x0, 0x0},
  {0x10cb0, 0x10cf0, 0x0, 0x0},
  {0x10cb1, 0x10cf1, 0x0, 0x0},
  {0x10cb2, 0x10cf2, 0x0, 0x0},
  {0x10d50, 0x10d70, 0x0, 0x0},
  {0x10d51, 0x10d71, 0x0, 0x0},
  {0x10d52, 0x10d72, 0x0, 0x0},
  {0x10d53, 0x10d73, 0x0, 0x0},
  {0x10d54, 0x10d74, 0x0, 0x0},
  {0x10d55, 0x10d75, 0x0, 0x0},
  {0x10d56, 0x10d76, 0x0, 0x0},
  {0x10d57, 0x10d77, 0x0, 0x0},
  {0x10d58, 0x10d78, 0x0, 0x0},
  {0x10d59, 0x10d79, 0x0, 0x0},
  {0x10d5a, 0x10d7a, 0x0, 0x0},
  {0x10d5b, 0x10d7b, 0x0, 0x0},
  {0x10d5c, 0x10d7c, 0x0, 0x0},
  {0x10d5d, 0x10d7d, 0x0, 0x0},
  {0x10d5e, 0x10d7e, 0x0, 0x0},
  {0x10d5f, 0x10d7f, 0x0, 0x0},
  {0x10d60, 0x10d80, 0x0, 0x0},
  {0x10d61, 0x10d81, 0x0, 0x0},
  {0x10d62, 0x10d82, 0x0, 0x0},
  {0x10d63, 0x10d83, 0x0, 0x0},
  {0x10d64, 0x10d84, 0x0, 0x0},
  {0x10d65, 0x10d85, 0x0, 0x0},
  {0x118a0, 0x118c0, 0x0, 0x0},
  {0x118a1, 0x118c1, 0x0, 0x0},
  {0x118a2, 0x118c2, 0x0, 0x0},
  {0x118a3, 0x118c3, 0x0, 0x0},
  {0x118a4, 0x118c4, 0x0, 0x0},
  {0x118a5, 0x118c5, 0x0, 0x0},
  {0x118a6, 0x118c6, 0x0, 0x0},
  {0x118a7, 0x118c7, 0x0, 0x0},
  {0x118a8, 0x118c8, 0x0, 0x0},
  {0x118a9, 0x118c9, 0x0, 0x0},
  {0x118aa, 0x118ca, 0x0, 0x0},
  {0x118ab, 0x118cb, 0x0, 0x0},
  {0x118ac, 0x118cc, 0x0, 0x0},
  {0x118ad, 0x118cd, 0x0, 0x0},
  {0x118ae, 0x118ce, 0x0, 0x0},
  {0x118af, 0x118cf, 0x0, 0x0},
  {0x118b0, 0x118d0, 0x0, 0x0},
  {0x118b1, 0x118d1, 0x0, 0x0},
  {0x118b2, 0x118d2, 0x0, 0x0},
  {0x118b3, 0x118d3, 0x0, 0x0},
  {0x118b4, 0x118d4, 0x0, 0x0},
  {0x118b5, 0x118d5, 0x0, 0x0},
  {0x118b6, 0x118d6, 0x0, 0x0},
  {0x118b7, 0x118d7, 0x0, 0x0},
  {0x118b8, 0x118d8, 0x0, 0x0},
  {0x118b9, 0x118d9, 0x0, 0x0},
  {0x118ba, 0x118da, 0x0, 0x0},
  {0x118bb, 0x118db, 0x0, 0x0},
  {0x118bc, 0x118dc, 0x0, 0x0},
  {0x118bd, 0x118dd, 0x0, 0x0},
  {0x118be, 0x118de, 0x0, 0x0},
  {0x118bf, 0x118df, 0x0, 0x0},
  {0x16e40, 0x16e60, 0x0, 0x0},
  {0x16e41, 0x16e61, 0x0, 0x0},
  {0x16e42, 0x16e62, 0x0, 0x0},
  {0x16e43, 0x16e63, 0x0, 0x0},
  {0x16e44, 0x16e64, 0x0, 0x0},
  {0x16e45, 0x16e65, 0x0, 0x0},
  {0x16e46, 0x16e66, 0x0, 0x0},
  {0x16e47, 0x16e67, 0x0, 0x0},
  {0x16e48, 0x16e68, 0x0, 0x0},
  {0x16e49, 0x16e69, 0x0, 0x0},
  {0x16e4a, 0x16e6a, 0x0, 0x0},
  {0x16e4b, 0x16e6b, 0x0, 0x0},
  {0x16e4c, 0x16e6c, 0x0, 0x0},
  {0x16e4d, 0x16e6d, 0x0, 0x0},
  {0x16e4e, 0x16e6e, 0x0, 0x0},
  {0x16e4f, 0x16e6f, 0x0, 0x0},
  {0x16e50, 0x16e70, 0x0, 0x0},
  {0x16e51, 0x16e71, 0x0, 0x0},
  {0x16e52, 0x16e72, 0x0, 0x0},
  {0x16e53, 0x16e73, 0x0, 0x0},
  {0x16e54, 0x16e74, 0x0, 0x0},
  {0x16e55, 0x16e75, 0x0, 0x0},
  {0x16e56, 0x16e76, 0x0, 0x0},
  {0x16e57, 0x16e77, 0x0, 0x0},
  {0x16e58, 0x16e78, 0x0, 0x0},
  {0x16e59, 0x16e79, 0x0, 0x0},
  {0x16e5a, 0x16e7a, 0x0, 0x0},
  {0x16e5b, 0x16e7b, 0x0, 0x0},
  {0x16e5c, 0x16e7c, 0x0, 0x0},
  {0x16e5d, 0x16e7d, 0x0, 0x0},
  {0x16e5e, 0x16e7e, 0x0, 0x0},
  {0x16e5f, 0x16e7f, 0x0, 0x0},
  {0x16ea0, 0x16ebb, 0x0, 0x0},
  {0x16ea1, 0x16ebc, 0x0, 0x0},
  {0x16ea2, 0x16ebd, 0x0, 0x0},
  {0x16ea3, 0x16ebe, 0x0, 0x0},
  {0x16ea4, 0x16ebf, 0x0, 0x0},
  {0x16ea5, 0x16ec0, 0x0, 0x0},
  {0x16ea6, 0x16ec1, 0x0, 0x0},
  {0x16ea7, 0x16ec2, 0x0, 0x0},
  {0x16ea8, 0x16ec3, 0x0, 0x0},
  {0x16ea9, 0x16ec4, 0x0, 0x0},
  {0x16eaa, 0x16ec5, 0x0, 0x0},
  {0x16eab, 0x16ec6, 0x0, 0x0},
  {0x16eac, 0x16ec7, 0x0, 0x0},
  {0x16ead, 0x16ec8, 0x0, 0x0},
  {0x16eae, 0x16ec9, 0x0, 0x0},
  {0x16eaf, 0x16eca, 0x0, 0x0},
  {0x16eb0, 0x16ecb, 0x0, 0x0},
  {0x16eb1, 0x16ecc, 0x0, 0x0},
  {0x16eb2, 0x16ecd, 0x0, 0x0},
  {0x16eb3, 0x16ece, 0x0, 0x0},
  {0x16eb4, 0x16ecf, 0x0, 0x0},
  {0x16eb5, 0x16ed0, 0x0, 0x0},
  {0x16eb6, 0x16ed1, 0x0, 0x0},
  {0x16eb7, 0x16ed2, 0x0, 0x0},
  {0x16eb8, 0x16ed3, 0x0, 0x0},
  {0x1e900, 0x1e922, 0x0, 0x0},
  {0x1e901, 0x1e923, 0x0, 0x0},
  {0x1e902, 0x1e924, 0x0, 0x0},
  {0x1e903, 0x1e925, 0x0, 0x0},
  {0x1e904, 0x1e926, 0x0, 0x0},
  {0x1e905, 0x1e927, 0x0, 0x0},
  {0x1e906, 0x1e928, 0x0, 0x0},
  {0x1e907, 0x1e929, 0x0, 0x0},
  {0x1e908, 0x1e92a, 0x0, 0x0},
  {0x1e909, 0x1e92b, 0x0, 0x0},
  {0x1e90a, 0x1e92c, 0x0, 0x0},
  {0x1e90b, 0x1e92d, 0x0, 0x0},
  {0x1e90c, 0x1e92e, 0x0, 0x0},
  {0x1e90d, 0x1e92f, 0x0, 0x0},
  {0x1e90e, 0x1e930, 0x0, 0x0},
  {0x1e90f, 0x1e931, 0x0, 0x0},
  {0x1e910, 0x1e932, 0x0, 0x0},
  {0x1e911, 0x1e933, 0x0, 0x0},
  {0x1e912, 0x1e934, 0x0, 0x0},
  {0x1e913, 0x1e935, 0x0, 0x0},
  {0x1e914, 0x1e936, 0x0, 0x0},
  {0x1e915, 0x1e937, 0x0, 0x0},
  {0x1e916, 0x1e938, 0x0, 0x0},
  {0x1e917, 0x1e939, 0x0, 0x0},
  {0x1e918, 0x1e93a, 0x0, 0x0},
  {0x1e919, 0x1e93b, 0x0, 0x0},
  {0x1e91a, 0x1e93c, 0x0, 0x0},
  {0x1e91b, 0x1e93d, 0x0, 0x0},
  {0x1e91c, 0x1e93e, 0x0, 0x0},
  {0x1e91d, 0x1e93f, 0x0, 0x0},
  {0x1e91e, 0x1e940, 0x0, 0x0},
  {0x1e91f, 0x1e941, 0x0, 0x0},
  {0x1e920, 0x1e942, 0x0, 0x0},
  {0x1e921, 0x1e943, 0x0, 0x0},
};
static const uint32_t prop_lowercase[677][2] = {
  {0x61, 0x7a},
  {0xaa, 0xaa},
  {0xb5, 0xb5},
  {0xba, 0xba},
  {0xdf, 0xf6},
  {0xf8, 0xff},
  {0x101, 0x101},
  {0x103, 0x103},
  {0x105, 0x105},
  {0x107, 0x107},
  {0x109, 0x109},
  {0x10b, 0x10b},
  {0x10d, 0x10d},
  {0x10f, 0x10f},
  {0x111, 0x111},
  {0x113, 0x113},
  {0x115, 0x115},
  {0x117, 0x117},
  {0x119, 0x119},
  {0x11b, 0x11b},
  {0x11d, 0x11d},
  {0x11f, 0x11f},
  {0x121, 0x121},
  {0x123, 0x123},
  {0x125, 0x125},
  {0x127, 0x127},
  {0x129, 0x129},
  {0x12b, 0x12b},
  {0x12d, 0x12d},
  {0x12f, 0x12f},
  {0x131, 0x131},
  {0x133, 0x133},
  {0x135, 0x135},
  {0x137, 0x138},
  {0x13a, 0x13a},
  {0x13c, 0x13c},
  {0x13e, 0x13e},
  {0x140, 0x140},
  {0x142, 0x142},
  {0x144, 0x144},
  {0x146, 0x146},
  {0x148, 0x149},
  {0x14b, 0x14b},
  {0x14d, 0x14d},
  {0x14f, 0x14f},
  {0x151, 0x151},
  {0x153, 0x153},
  {0x155, 0x155},
  {0x157, 0x157},
  {0x159, 0x159},
  {0x15b, 0x15b},
  {0x15d, 0x15d},
  {0x15f, 0x15f},
  {0x161, 0x161},
  {0x163, 0x163},
  {0x165, 0x165},
  {0x167, 0x167},
  {0x169, 0x169},
  {0x16b, 0x16b},
  {0x16d, 0x16d},
  {0x16f, 0x16f},
  {0x171, 0x171},
  {0x173, 0x173},
  {0x175, 0x175},
  {0x177, 0x177},
  {0x17a, 0x17a},
  {0x17c, 0x17c},
  {0x17e, 0x180},
  {0x183, 0x183},
  {0x185, 0x185},
  {0x188, 0x188},
  {0x18c, 0x18d},
  {0x192, 0x192},
  {0x195, 0x195},
  {0x199, 0x19b},
  {0x19e, 0x19e},
  {0x1a1, 0x1a1},
  {0x1a3, 0x1a3},
  {0x1a5, 0x1a5},
  {0x1a8, 0x1a8},
  {0x1aa, 0x1ab},
  {0x1ad, 0x1ad},
  {0x1b0, 0x1b0},
  {0x1b4, 0x1b4},
  {0x1b6, 0x1b6},
  {0x1b9, 0x1ba},
  {0x1bd, 0x1bf},
  {0x1c6, 0x1c6},
  {0x1c9, 0x1c9},
  {0x1cc, 0x1cc},
  {0x1ce, 0x1ce},
  {0x1d0, 0x1d0},
  {0x1d2, 0x1d2},
  {0x1d4, 0x1d4},
  {0x1d6, 0x1d6},
  {0x1d8, 0x1d8},
  {0x1da, 0x1da},
  {0x1dc, 0x1dd},
  {0x1df, 0x1df},
  {0x1e1, 0x1e1},
  {0x1e3, 0x1e3},
  {0x1e5, 0x1e5},
  {0x1e7, 0x1e7},
  {0x1e9, 0x1e9},
  {0x1eb, 0x1eb},
  {0x1ed, 0x1ed},
  {0x1ef, 0x1f0},
  {0x1f3, 0x1f3},
  {0x1f5, 0x1f5},
  {0x1f9, 0x1f9},
  {0x1fb, 0x1fb},
  {0x1fd, 0x1fd},
  {0x1ff, 0x1ff},
  {0x201, 0x201},
  {0x203, 0x203},
  {0x205, 0x205},
  {0x207, 0x207},
  {0x209, 0x209},
  {0x20b, 0x20b},
  {0x20d, 0x20d},
  {0x20f, 0x20f},
  {0x211, 0x211},
  {0x213, 0x213},
  {0x215, 0x215},
  {0x217, 0x217},
  {0x219, 0x219},
  {0x21b, 0x21b},
  {0x21d, 0x21d},
  {0x21f, 0x21f},
  {0x221, 0x221},
  {0x223, 0x223},
  {0x225, 0x225},
  {0x227, 0x227},
  {0x229, 0x229},
  {0x22b, 0x22b},
  {0x22d, 0x22d},
  {0x22f, 0x22f},
  {0x231, 0x231},
  {0x233, 0x239},
  {0x23c, 0x23c},
  {0x23f, 0x240},
  {0x242, 0x242},
  {0x247, 0x247},
  {0x249, 0x249},
  {0x24b, 0x24b},
  {0x24d, 0x24d},
  {0x24f, 0x293},
  {0x296, 0x2b8},
  {0x2c0, 0x2c1},
  {0x2e0, 0x2e4},
  {0x345, 0x345},
  {0x371, 0x371},
  {0x373, 0x373},
  {0x377, 0x377},
  {0x37a, 0x37d},
  {0x390, 0x390},
  {0x3ac, 0x3ce},
  {0x3d0, 0x3d1},
  {0x3d5, 0x3d7},
  {0x3d9, 0x3d9},
  {0x3db, 0x3db},
  {0x3dd, 0x3dd},
  {0x3df, 0x3df},
  {0x3e1, 0x3e1},
  {0x3e3, 0x3e3},
  {0x3e5, 0x3e5},
  {0x3e7, 0x3e7},
  {0x3e9, 0x3e9},
  {0x3eb, 0x3eb},
  {0x3ed, 0x3ed},
  {0x3ef, 0x3f3},
  {0x3f5, 0x3f5},
  {0x3f8, 0x3f8},
  {0x3fb, 0x3fc},
  {0x430, 0x45f},
  {0x461, 0x461},
  {0x463, 0x463},
  {0x465, 0x465},
  {0x467, 0x467},
  {0x469, 0x469},
  {0x46b, 0x46b},
  {0x46d, 0x46d},
  {0x46f, 0x46f},
  {0x471, 0x471},
  {0x473, 0x473},
  {0x475, 0x475},
  {0x477, 0x477},
  {0x479, 0x479},
  {0x47b, 0x47b},
  {0x47d, 0x47d},
  {0x47f, 0x47f},
  {0x481, 0x481},
  {0x48b, 0x48b},
  {0x48d, 0x48d},
  {0x48f, 0x48f},
  {0x491, 0x491},
  {0x493, 0x493},
  {0x495, 0x495},
  {0x497, 0x497},
  {0x499, 0x499},
  {0x49b, 0x49b},
  {0x49d, 0x49d},
  {0x49f, 0x49f},
  {0x4a1, 0x4a1},
  {0x4a3, 0x4a3},
  {0x4a5, 0x4a5},
  {0x4a7, 0x4a7},
  {0x4a9, 0x4a9},
  {0x4ab, 0x4ab},
  {0x4ad, 0x4ad},
  {0x4af, 0x4af},
  {0x4b1, 0x4b1},
  {0x4b3, 0x4b3},
  {0x4b5, 0x4b5},
  {0x4b7, 0x4b7},
  {0x4b9, 0x4b9},
  {0x4bb, 0x4bb},
  {0x4bd, 0x4bd},
  {0x4bf, 0x4bf},
  {0x4c2, 0x4c2},
  {0x4c4, 0x4c4},
  {0x4c6, 0x4c6},
  {0x4c8, 0x4c8},
  {0x4ca, 0x4ca},
  {0x4cc, 0x4cc},
  {0x4ce, 0x4cf},
  {0x4d1, 0x4d1},
  {0x4d3, 0x4d3},
  {0x4d5, 0x4d5},
  {0x4d7, 0x4d7},
  {0x4d9, 0x4d9},
  {0x4db, 0x4db},
  {0x4dd, 0x4dd},
  {0x4df, 0x4df},
  {0x4e1, 0x4e1},
  {0x4e3, 0x4e3},
  {0x4e5, 0x4e5},
  {0x4e7, 0x4e7},
  {0x4e9, 0x4e9},
  {0x4eb, 0x4eb},
  {0x4ed, 0x4ed},
  {0x4ef, 0x4ef},
  {0x4f1, 0x4f1},
  {0x4f3, 0x4f3},
  {0x4f5, 0x4f5},
  {0x4f7, 0x4f7},
  {0x4f9, 0x4f9},
  {0x4fb, 0x4fb},
  {0x4fd, 0x4fd},
  {0x4ff, 0x4ff},
  {0x501, 0x501},
  {0x503, 0x503},
  {0x505, 0x505},
  {0x507, 0x507},
  {0x509, 0x509},
  {0x50b, 0x50b},
  {0x50d, 0x50d},
  {0x50f, 0x50f},
  {0x511, 0x511},
  {0x513, 0x513},
  {0x515, 0x515},
  {0x517, 0x517},
  {0x519, 0x519},
  {0x51b, 0x51b},
  {0x51d, 0x51d},
  {0x51f, 0x51f},
  {0x521, 0x521},
  {0x523, 0x523},
  {0x525, 0x525},
  {0x527, 0x527},
  {0x529, 0x529},
  {0x52b, 0x52b},
  {0x52d, 0x52d},
  {0x52f, 0x52f},
  {0x560, 0x588},
  {0x10d0, 0x10fa},
  {0x10fc, 0x10ff},
  {0x13f8, 0x13fd},
  {0x1c80, 0x1c88},
  {0x1c8a, 0x1c8a},
  {0x1d00, 0x1dbf},
  {0x1e01, 0x1e01},
  {0x1e03, 0x1e03},
  {0x1e05, 0x1e05},
  {0x1e07, 0x1e07},
  {0x1e09, 0x1e09},
  {0x1e0b, 0x1e0b},
  {0x1e0d, 0x1e0d},
  {0x1e0f, 0x1e0f},
  {0x1e11, 0x1e11},
  {0x1e13, 0x1e13},
  {0x1e15, 0x1e15},
  {0x1e17, 0x1e17},
  {0x1e19, 0x1e19},
  {0x1e1b, 0x1e1b},
  {0x1e1d, 0x1e1d},
  {0x1e1f, 0x1e1f},
  {0x1e21, 0x1e21},
  {0x1e23, 0x1e23},
  {0x1e25, 0x1e25},
  {0x1e27, 0x1e27},
  {0x1e29, 0x1e29},
  {0x1e2b, 0x1e2b},
  {0x1e2d, 0x1e2d},
  {0x1e2f, 0x1e2f},
  {0x1e31, 0x1e31},
  {0x1e33, 0x1e33},
  {0x1e35, 0x1e35},
  {0x1e37, 0x1e37},
  {0x1e39, 0x1e39},
  {0x1e3b, 0x1e3b},
  {0x1e3d, 0x1e3d},
  {0x1e3f, 0x1e3f},
  {0x1e41, 0x1e41},
  {0x1e43, 0x1e43},
  {0x1e45, 0x1e45},
  {0x1e47, 0x1e47},
  {0x1e49, 0x1e49},
  {0x1e4b, 0x1e4b},
  {0x1e4d, 0x1e4d},
  {0x1e4f, 0x1e4f},
  {0x1e51, 0x1e51},
  {0x1e53, 0x1e53},
  {0x1e55, 0x1e55},
  {0x1e57, 0x1e57},
  {0x1e59, 0x1e59},
  {0x1e5b, 0x1e5b},
  {0x1e5d, 0x1e5d},
  {0x1e5f, 0x1e5f},
  {0x1e61, 0x1e61},
  {0x1e63, 0x1e63},
  {0x1e65, 0x1e65},
  {0x1e67, 0x1e67},
  {0x1e69, 0x1e69},
  {0x1e6b, 0x1e6b},
  {0x1e6d, 0x1e6d},
  {0x1e6f, 0x1e6f},
  {0x1e71, 0x1e71},
  {0x1e73, 0x1e73},
  {0x1e75, 0x1e75},
  {0x1e77, 0x1e77},
  {0x1e79, 0x1e79},
  {0x1e7b, 0x1e7b},
  {0x1e7d, 0x1e7d},
  {0x1e7f, 0x1e7f},
  {0x1e81, 0x1e81},
  {0x1e83, 0x1e83},
  {0x1e85, 0x1e85},
  {0x1e87, 0x1e87},
  {0x1e89, 0x1e89},
  {0x1e8b, 0x1e8b},
  {0x1e8d, 0x1e8d},
  {0x1e8f, 0x1e8f},
  {0x1e91, 0x1e91},
  {0x1e93, 0x1e93},
  {0x1e95, 0x1e9d},
  {0x1e9f, 0x1e9f},
  {0x1ea1, 0x1ea1},
  {0x1ea3, 0x1ea3},
  {0x1ea5, 0x1ea5},
  {0x1ea7, 0x1ea7},
  {0x1ea9, 0x1ea9},
  {0x1eab, 0x1eab},
  {0x1ead, 0x1ead},
  {0x1eaf, 0x1eaf},
  {0x1eb1, 0x1eb1},
  {0x1eb3, 0x1eb3},
  {0x1eb5, 0x1eb5},
  {0x1eb7, 0x1eb7},
  {0x1eb9, 0x1eb9},
  {0x1ebb, 0x1ebb},
  {0x1ebd, 0x1ebd},
  {0x1ebf, 0x1ebf},
  {0x1ec1, 0x1ec1},
  {0x1ec3, 0x1ec3},
  {0x1ec5, 0x1ec5},
  {0x1ec7, 0x1ec7},
  {0x1ec9, 0x1ec9},
  {0x1ecb, 0x1ecb},
  {0x1ecd, 0x1ecd},
  {0x1ecf, 0x1ecf},
  {0x1ed1, 0x1ed1},
  {0x1ed3, 0x1ed3},
  {0x1ed5, 0x1ed5},
  {0x1ed7, 0x1ed7},
  {0x1ed9, 0x1ed9},
  {0x1edb, 0x1edb},
  {0x1edd, 0x1edd},
  {0x1edf, 0x1edf},
  {0x1ee1, 0x1ee1},
  {0x1ee3, 0x1ee3},
  {0x1ee5, 0x1ee5},
  {0x1ee7, 0x1ee7},
  {0x1ee9, 0x1ee9},
  {0x1eeb, 0x1eeb},
  {0x1eed, 0x1eed},
  {0x1eef, 0x1eef},
  {0x1ef1, 0x1ef1},
  {0x1ef3, 0x1ef3},
  {0x1ef5, 0x1ef5},
  {0x1ef7, 0x1ef7},
  {0x1ef9, 0x1ef9},
  {0x1efb, 0x1efb},
  {0x1efd, 0x1efd},
  {0x1eff, 0x1f07},
  {0x1f10, 0x1f15},
  {0x1f20, 0x1f27},
  {0x1f30, 0x1f37},
  {0x1f40, 0x1f45},
  {0x1f50, 0x1f57},
  {0x1f60, 0x1f67},
  {0x1f70, 0x1f7d},
  {0x1f80, 0x1f87},
  {0x1f90, 0x1f97},
  {0x1fa0, 0x1fa7},
  {0x1fb0, 0x1fb4},
  {0x1fb6, 0x1fb7},
  {0x1fbe, 0x1fbe},
  {0x1fc2, 0x1fc4},
  {0x1fc6, 0x1fc7},
  {0x1fd0, 0x1fd3},
  {0x1fd6, 0x1fd7},
  {0x1fe0, 0x1fe7},
  {0x1ff2, 0x1ff4},
  {0x1ff6, 0x1ff7},
  {0x2071, 0x2071},
  {0x207f, 0x207f},
  {0x2090, 0x209c},
  {0x210a, 0x210a},
  {0x210e, 0x210f},
  {0x2113, 0x2113},
  {0x212f, 0x212f},
  {0x2134, 0x2134},
  {0x2139, 0x2139},
  {0x213c, 0x213d},
  {0x2146, 0x2149},
  {0x214e, 0x214e},
  {0x2170, 0x217f},
  {0x2184, 0x2184},
  {0x24d0, 0x24e9},
  {0x2c30, 0x2c5f},
  {0x2c61, 0x2c61},
  {0x2c65, 0x2c66},
  {0x2c68, 0x2c68},
  {0x2c6a, 0x2c6a},
  {0x2c6c, 0x2c6c},
  {0x2c71, 0x2c71},
  {0x2c73, 0x2c74},
  {0x2c76, 0x2c7d},
  {0x2c81, 0x2c81},
  {0x2c83, 0x2c83},
  {0x2c85, 0x2c85},
  {0x2c87, 0x2c87},
  {0x2c89, 0x2c89},
  {0x2c8b, 0x2c8b},
  {0x2c8d, 0x2c8d},
  {0x2c8f, 0x2c8f},
  {0x2c91, 0x2c91},
  {0x2c93, 0x2c93},
  {0x2c95, 0x2c95},
  {0x2c97, 0x2c97},
  {0x2c99, 0x2c99},
  {0x2c9b, 0x2c9b},
  {0x2c9d, 0x2c9d},
  {0x2c9f, 0x2c9f},
  {0x2ca1, 0x2ca1},
  {0x2ca3, 0x2ca3},
  {0x2ca5, 0x2ca5},
  {0x2ca7, 0x2ca7},
  {0x2ca9, 0x2ca9},
  {0x2cab, 0x2cab},
  {0x2cad, 0x2cad},
  {0x2caf, 0x2caf},
  {0x2cb1, 0x2cb1},
  {0x2cb3, 0x2cb3},
  {0x2cb5, 0x2cb5},
  {0x2cb7, 0x2cb7},
  {0x2cb9, 0x2cb9},
  {0x2cbb, 0x2cbb},
  {0x2cbd, 0x2cbd},
  {0x2cbf, 0x2cbf},
  {0x2cc1, 0x2cc1},
  {0x2cc3, 0x2cc3},
  {0x2cc5, 0x2cc5},
  {0x2cc7, 0x2cc7},
  {0x2cc9, 0x2cc9},
  {0x2ccb, 0x2ccb},
  {0x2ccd, 0x2ccd},
  {0x2ccf, 0x2ccf},
  {0x2cd1, 0x2cd1},
  {0x2cd3, 0x2cd3},
  {0x2cd5, 0x2cd5},
  {0x2cd7, 0x2cd7},
  {0x2cd9, 0x2cd9},
  {0x2cdb, 0x2cdb},
  {0x2cdd, 0x2cdd},
  {0x2cdf, 0x2cdf},
  {0x2ce1, 0x2ce1},
  {0x2ce3, 0x2ce4},
  {0x2cec, 0x2cec},
  {0x2cee, 0x2cee},
  {0x2cf3, 0x2cf3},
  {0x2d00, 0x2d25},
  {0x2d27, 0x2d27},
  {0x2d2d, 0x2d2d},
  {0xa641, 0xa641},
  {0xa643, 0xa643},
  {0xa645, 0xa645},
  {0xa647, 0xa647},
  {0xa649, 0xa649},
  {0xa64b, 0xa64b},
  {0xa64d, 0xa64d},
  {0xa64f, 0xa64f},
  {0xa651, 0xa651},
  {0xa653, 0xa653},
  {0xa655, 0xa655},
  {0xa657, 0xa657},
  {0xa659, 0xa659},
  {0xa65b, 0xa65b},
  {0xa65d, 0xa65d},
  {0xa65f, 0xa65f},
  {0xa661, 0xa661},
  {0xa663, 0xa663},
  {0xa665, 0xa665},
  {0xa667, 0xa667},
  {0xa669, 0xa669},
  {0xa66b, 0xa66b},
  {0xa66d, 0xa66d},
  {0xa681, 0xa681},
  {0xa683, 0xa683},
  {0xa685, 0xa685},
  {0xa687, 0xa687},
  {0xa689, 0xa689},
  {0xa68b, 0xa68b},
  {0xa68d, 0xa68d},
  {0xa68f, 0xa68f},
  {0xa691, 0xa691},
  {0xa693, 0xa693},
  {0xa695, 0xa695},
  {0xa697, 0xa697},
  {0xa699, 0xa699},
  {0xa69b, 0xa69d},
  {0xa723, 0xa723},
  {0xa725, 0xa725},
  {0xa727, 0xa727},
  {0xa729, 0xa729},
  {0xa72b, 0xa72b},
  {0xa72d, 0xa72d},
  {0xa72f, 0xa731},
  {0xa733, 0xa733},
  {0xa735, 0xa735},
  {0xa737, 0xa737},
  {0xa739, 0xa739},
  {0xa73b, 0xa73b},
  {0xa73d, 0xa73d},
  {0xa73f, 0xa73f},
  {0xa741, 0xa741},
  {0xa743, 0xa743},
  {0xa745, 0xa745},
  {0xa747, 0xa747},
  {0xa749, 0xa749},
  {0xa74b, 0xa74b},
  {0xa74d, 0xa74d},
  {0xa74f, 0xa74f},
  {0xa751, 0xa751},
  {0xa753, 0xa753},
  {0xa755, 0xa755},
  {0xa757, 0xa757},
  {0xa759, 0xa759},
  {0xa75b, 0xa75b},
  {0xa75d, 0xa75d},
  {0xa75f, 0xa75f},
  {0xa761, 0xa761},
  {0xa763, 0xa763},
  {0xa765, 0xa765},
  {0xa767, 0xa767},
  {0xa769, 0xa769},
  {0xa76b, 0xa76b},
  {0xa76d, 0xa76d},
  {0xa76f, 0xa778},
  {0xa77a, 0xa77a},
  {0xa77c, 0xa77c},
  {0xa77f, 0xa77f},
  {0xa781, 0xa781},
  {0xa783, 0xa783},
  {0xa785, 0xa785},
  {0xa787, 0xa787},
  {0xa78c, 0xa78c},
  {0xa78e, 0xa78e},
  {0xa791, 0xa791},
  {0xa793, 0xa795},
  {0xa797, 0xa797},
  {0xa799, 0xa799},
  {0xa79b, 0xa79b},
  {0xa79d, 0xa79d},
  {0xa79f, 0xa79f},
  {0xa7a1, 0xa7a1},
  {0xa7a3, 0xa7a3},
  {0xa7a5, 0xa7a5},
  {0xa7a7, 0xa7a7},
  {0xa7a9, 0xa7a9},
  {0xa7af, 0xa7af},
  {0xa7b5, 0xa7b5},
  {0xa7b7, 0xa7b7},
  {0xa7b9, 0xa7b9},
  {0xa7bb, 0xa7bb},
  {0xa7bd, 0xa7bd},
  {0xa7bf, 0xa7bf},
  {0xa7c1, 0xa7c1},
  {0xa7c3, 0xa7c3},
  {0xa7c8, 0xa7c8},
  {0xa7ca, 0xa7ca},
  {0xa7cd, 0xa7cd},
  {0xa7cf, 0xa7cf},
  {0xa7d1, 0xa7d1},
  {0xa7d3, 0xa7d3},
  {0xa7d5, 0xa7d5},
  {0xa7d7, 0xa7d7},
  {0xa7d9, 0xa7d9},
  {0xa7db, 0xa7db},
  {0xa7f1, 0xa7f4},
  {0xa7f6, 0xa7f6},
  {0xa7f8, 0xa7fa},
  {0xab30, 0xab5a},
  {0xab5c, 0xab69},
  {0xab70, 0xabbf},
  {0xfb00, 0xfb06},
  {0xfb13, 0xfb17},
  {0xff41, 0xff5a},
  {0x10428, 0x1044f},
  {0x104d8, 0x104fb},
  {0x10597, 0x105a1},
  {0x105a3, 0x105b1},
  {0x105b3, 0x105b9},
  {0x105bb, 0x105bc},
  {0x10780, 0x10780},
  {0x10783, 0x10785},
  {0x10787, 0x107b0},
  {0x107b2, 0x107ba},
  {0x10cc0, 0x10cf2},
  {0x10d70, 0x10d85},
  {0x118c0, 0x118df},
  {0x16e60, 0x16e7f},
  {0x16ebb, 0x16ed3},
  {0x1d41a, 0x1d433},
  {0x1d44e, 0x1d454},
  {0x1d456, 0x1d467},
  {0x1d482, 0x1d49b},
  {0x1d4b6, 0x1d4b9},
  {0x1d4bb, 0x1d4bb},
  {0x1d4bd, 0x1d4c3},
  {0x1d4c5, 0x1d4cf},
  {0x1d4ea, 0x1d503},
  {0x1d51e, 0x1d537},
  {0x1d552, 0x1d56b},
  {0x1d586, 0x1d59f},
  {0x1d5ba, 0x1d5d3},
  {0x1d5ee, 0x1d607},
  {0x1d622, 0x1d63b},
  {0x1d656, 0x1d66f},
  {0x1d68a, 0x1d6a5},
  {0x1d6c2, 0x1d6da},
  {0x1d6dc, 0x1d6e1},
  {0x1d6fc, 0x1d714},
  {0x1d716, 0x1d71b},
  {0x1d736, 0x1d74e},
  {0x1d750, 0x1d755},
  {0x1d770, 0x1d788},
  {0x1d78a, 0x1d78f},
  {0x1d7aa, 0x1d7c2},
  {0x1d7c4, 0x1d7c9},
  {0x1d7cb, 0x1d7cb},
  {0x1df00, 0x1df09},
  {0x1df0b, 0x1df1e},
  {0x1df25, 0x1df2a},
  {0x1e030, 0x1e06d},
  {0x1e922, 0x1e943},
};
static const uint32_t prop_uppercase[660][2] = {
  {0x41, 0x5a},
  {0xc0, 0xd6},
  {0xd8, 0xde},
  {0x100, 0x100},
  {0x102, 0x102},
  {0x104, 0x104},
  {0x106, 0x106},
  {0x108, 0x108},
  {0x10a, 0x10a},
  {0x10c, 0x10c},
  {0x10e, 0x10e},
  {0x110, 0x110},
  {0x112, 0x112},
  {0x114, 0x114},
  {0x116, 0x116},
  {0x118, 0x118},
  {0x11a, 0x11a},
  {0x11c, 0x11c},
  {0x11e, 0x11e},
  {0x120, 0x120},
  {0x122, 0x122},
  {0x124, 0x124},
  {0x126, 0x126},
  {0x128, 0x128},
  {0x12a, 0x12a},
  {0x12c, 0x12c},
  {0x12e, 0x12e},
  {0x130, 0x130},
  {0x132, 0x132},
  {0x134, 0x134},
  {0x136, 0x136},
  {0x139, 0x139},
  {0x13b, 0x13b},
  {0x13d, 0x13d},
  {0x13f, 0x13f},
  {0x141, 0x141},
  {0x143, 0x143},
  {0x145, 0x145},
  {0x147, 0x147},
  {0x14a, 0x14a},
  {0x14c, 0x14c},
  {0x14e, 0x14e},
  {0x150, 0x150},
  {0x152, 0x152},
  {0x154, 0x154},
  {0x156, 0x156},
  {0x158, 0x158},
  {0x15a, 0x15a},
  {0x15c, 0x15c},
  {0x15e, 0x15e},
  {0x160, 0x160},
  {0x162, 0x162},
  {0x164, 0x164},
  {0x166, 0x166},
  {0x168, 0x168},
  {0x16a, 0x16a},
  {0x16c, 0x16c},
  {0x16e, 0x16e},
  {0x170, 0x170},
  {0x172, 0x172},
  {0x174, 0x174},
  {0x176, 0x176},
  {0x178, 0x179},
  {0x17b, 0x17b},
  {0x17d, 0x17d},
  {0x181, 0x182},
  {0x184, 0x184},
  {0x186, 0x187},
  {0x189, 0x18b},
  {0x18e, 0x191},
  {0x193, 0x194},
  {0x196, 0x198},
  {0x19c, 0x19d},
  {0x19f, 0x1a0},
  {0x1a2, 0x1a2},
  {0x1a4, 0x1a4},
  {0x1a6, 0x1a7},
  {0x1a9, 0x1a9},
  {0x1ac, 0x1ac},
  {0x1ae, 0x1af},
  {0x1b1, 0x1b3},
  {0x1b5, 0x1b5},
  {0x1b7, 0x1b8},
  {0x1bc, 0x1bc},
  {0x1c4, 0x1c4},
  {0x1c7, 0x1c7},
  {0x1ca, 0x1ca},
  {0x1cd, 0x1cd},
  {0x1cf, 0x1cf},
  {0x1d1, 0x1d1},
  {0x1d3, 0x1d3},
  {0x1d5, 0x1d5},
  {0x1d7, 0x1d7},
  {0x1d9, 0x1d9},
  {0x1db, 0x1db},
  {0x1de, 0x1de},
  {0x1e0, 0x1e0},
  {0x1e2, 0x1e2},
  {0x1e4, 0x1e4},
  {0x1e6, 0x1e6},
  {0x1e8, 0x1e8},
  {0x1ea, 0x1ea},
  {0x1ec, 0x1ec},
  {0x1ee, 0x1ee},
  {0x1f1, 0x1f1},
  {0x1f4, 0x1f4},
  {0x1f6, 0x1f8},
  {0x1fa, 0x1fa},
  {0x1fc, 0x1fc},
  {0x1fe, 0x1fe},
  {0x200, 0x200},
  {0x202, 0x202},
  {0x204, 0x204},
  {0x206, 0x206},
  {0x208, 0x208},
  {0x20a, 0x20a},
  {0x20c, 0x20c},
  {0x20e, 0x20e},
  {0x210, 0x210},
  {0x212, 0x212},
  {0x214, 0x214},
  {0x216, 0x216},
  {0x218, 0x218},
  {0x21a, 0x21a},
  {0x21c, 0x21c},
  {0x21e, 0x21e},
  {0x220, 0x220},
  {0x222, 0x222},
  {0x224, 0x224},
  {0x226, 0x226},
  {0x228, 0x228},
  {0x22a, 0x22a},
  {0x22c, 0x22c},
  {0x22e, 0x22e},
  {0x230, 0x230},
  {0x232, 0x232},
  {0x23a, 0x23b},
  {0x23d, 0x23e},
  {0x241, 0x241},
  {0x243, 0x246},
  {0x248, 0x248},
  {0x24a, 0x24a},
  {0x24c, 0x24c},
  {0x24e, 0x24e},
  {0x370, 0x370},
  {0x372, 0x372},
  {0x376, 0x376},
  {0x37f, 0x37f},
  {0x386, 0x386},
  {0x388, 0x38a},
  {0x38c, 0x38c},
  {0x38e, 0x38f},
  {0x391, 0x3a1},
  {0x3a3, 0x3ab},
  {0x3cf, 0x3cf},
  {0x3d2, 0x3d4},
  {0x3d8, 0x3d8},
  {0x3da, 0x3da},
  {0x3dc, 0x3dc},
  {0x3de, 0x3de},
  {0x3e0, 0x3e0},
  {0x3e2, 0x3e2},
  {0x3e4, 0x3e4},
  {0x3e6, 0x3e6},
  {0x3e8, 0x3e8},
  {0x3ea, 0x3ea},
  {0x3ec, 0x3ec},
  {0x3ee, 0x3ee},
  {0x3f4, 0x3f4},
  {0x3f7, 0x3f7},
  {0x3f9, 0x3fa},
  {0x3fd, 0x42f},
  {0x460, 0x460},
  {0x462, 0x462},
  {0x464, 0x464},
  {0x466, 0x466},
  {0x468, 0x468},
  {0x46a, 0x46a},
  {0x46c, 0x46c},
  {0x46e, 0x46e},
  {0x470, 0x470},
  {0x472, 0x472},
  {0x474, 0x474},
  {0x476, 0x476},
  {0x478, 0x478},
  {0x47a, 0x47a},
  {0x47c, 0x47c},
  {0x47e, 0x47e},
  {0x480, 0x480},
  {0x48a, 0x48a},
  {0x48c, 0x48c},
  {0x48e, 0x48e},
  {0x490, 0x490},
  {0x492, 0x492},
  {0x494, 0x494},
  {0x496, 0x496},
  {0x498, 0x498},
  {0x49a, 0x49a},
  {0x49c, 0x49c},
  {0x49e, 0x49e},
  {0x4a0, 0x4a0},
  {0x4a2, 0x4a2},
  {0x4a4, 0x4a4},
  {0x4a6, 0x4a6},
  {0x4a8, 0x4a8},
  {0x4aa, 0x4aa},
  {0x4ac, 0x4ac},
  {0x4ae, 0x4ae},
  {0x4b0, 0x4b0},
  {0x4b2, 0x4b2},
  {0x4b4, 0x4b4},
  {0x4b6, 0x4b6},
  {0x4b8, 0x4b8},
  {0x4ba, 0x4ba},
  {0x4bc, 0x4bc},
  {0x4be, 0x4be},
  {0x4c0, 0x4c1},
  {0x4c3, 0x4c3},
  {0x4c5, 0x4c5},
  {0x4c7, 0x4c7},
  {0x4c9, 0x4c9},
  {0x4cb, 0x4cb},
  {0x4cd, 0x4cd},
  {0x4d0, 0x4d0},
  {0x4d2, 0x4d2},
  {0x4d4, 0x4d4},
  {0x4d6, 0x4d6},
  {0x4d8, 0x4d8},
  {0x4da, 0x4da},
  {0x4dc, 0x4dc},
  {0x4de, 0x4de},
  {0x4e0, 0x4e0},
  {0x4e2, 0x4e2},
  {0x4e4, 0x4e4},
  {0x4e6, 0x4e6},
  {0x4e8, 0x4e8},
  {0x4ea, 0x4ea},
  {0x4ec, 0x4ec},
  {0x4ee, 0x4ee},
  {0x4f0, 0x4f0},
  {0x4f2, 0x4f2},
  {0x4f4, 0x4f4},
  {0x4f6, 0x4f6},
  {0x4f8, 0x4f8},
  {0x4fa, 0x4fa},
  {0x4fc, 0x4fc},
  {0x4fe, 0x4fe},
  {0x500, 0x500},
  {0x502, 0x502},
  {0x504, 0x504},
  {0x506, 0x506},
  {0x508, 0x508},
  {0x50a, 0x50a},
  {0x50c, 0x50c},
  {0x50e, 0x50e},
  {0x510, 0x510},
  {0x512, 0x512},
  {0x514, 0x514},
  {0x516, 0x516},
  {0x518, 0x518},
  {0x51a, 0x51a},
  {0x51c, 0x51c},
  {0x51e, 0x51e},
  {0x520, 0x520},
  {0x522, 0x522},
  {0x524, 0x524},
  {0x526, 0x526},
  {0x528, 0x528},
  {0x52a, 0x52a},
  {0x52c, 0x52c},
  {0x52e, 0x52e},
  {0x531, 0x556},
  {0x10a0, 0x10c5},
  {0x10c7, 0x10c7},
  {0x10cd, 0x10cd},
  {0x13a0, 0x13f5},
  {0x1c89, 0x1c89},
  {0x1c90, 0x1cba},
  {0x1cbd, 0x1cbf},
  {0x1e00, 0x1e00},
  {0x1e02, 0x1e02},
  {0x1e04, 0x1e04},
  {0x1e06, 0x1e06},
  {0x1e08, 0x1e08},
  {0x1e0a, 0x1e0a},
  {0x1e0c, 0x1e0c},
  {0x1e0e, 0x1e0e},
  {0x1e10, 0x1e10},
  {0x1e12, 0x1e12},
  {0x1e14, 0x1e14},
  {0x1e16, 0x1e16},
  {0x1e18, 0x1e18},
  {0x1e1a, 0x1e1a},
  {0x1e1c, 0x1e1c},
  {0x1e1e, 0x1e1e},
  {0x1e20, 0x1e20},
  {0x1e22, 0x1e22},
  {0x1e24, 0x1e24},
  {0x1e26, 0x1e26},
  {0x1e28, 0x1e28},
  {0x1e2a, 0x1e2a},
  {0x1e2c, 0x1e2c},
  {0x1e2e, 0x1e2e},
  {0x1e30, 0x1e30},
  {0x1e32, 0x1e32},
  {0x1e34, 0x1e34},
  {0x1e36, 0x1e36},
  {0x1e38, 0x1e38},
  {0x1e3a, 0x1e3a},
  {0x1e3c, 0x1e3c},
  {0x1e3e, 0x1e3e},
  {0x1e40, 0x1e40},
  {0x1e42, 0x1e42},
  {0x1e44, 0x1e44},
  {0x1e46, 0x1e46},
  {0x1e48, 0x1e48},
  {0x1e4a, 0x1e4a},
  {0x1e4c, 0x1e4c},
  {0x1e4e, 0x1e4e},
  {0x1e50, 0x1e50},
  {0x1e52, 0x1e52},
  {0x1e54, 0x1e54},
  {0x1e56, 0x1e56},
  {0x1e58, 0x1e58},
  {0x1e5a, 0x1e5a},
  {0x1e5c, 0x1e5c},
  {0x1e5e, 0x1e5e},
  {0x1e60, 0x1e60},
  {0x1e62, 0x1e62},
  {0x1e64, 0x1e64},
  {0x1e66, 0x1e66},
  {0x1e68, 0x1e68},
  {0x1e6a, 0x1e6a},
  {0x1e6c, 0x1e6c},
  {0x1e6e, 0x1e6e},
  {0x1e70, 0x1e70},
  {0x1e72, 0x1e72},
  {0x1e74, 0x1e74},
  {0x1e76, 0x1e76},
  {0x1e78, 0x1e78},
  {0x1e7a, 0x1e7a},
  {0x1e7c, 0x1e7c},
  {0x1e7e, 0x1e7e},
  {0x1e80, 0x1e80},
  {0x1e82, 0x1e82},
  {0x1e84, 0x1e84},
  {0x1e86, 0x1e86},
  {0x1e88, 0x1e88},
  {0x1e8a, 0x1e8a},
  {0x1e8c, 0x1e8c},
  {0x1e8e, 0x1e8e},
  {0x1e90, 0x1e90},
  {0x1e92, 0x1e92},
  {0x1e94, 0x1e94},
  {0x1e9e, 0x1e9e},
  {0x1ea0, 0x1ea0},
  {0x1ea2, 0x1ea2},
  {0x1ea4, 0x1ea4},
  {0x1ea6, 0x1ea6},
  {0x1ea8, 0x1ea8},
  {0x1eaa, 0x1eaa},
  {0x1eac, 0x1eac},
  {0x1eae, 0x1eae},
  {0x1eb0, 0x1eb0},
  {0x1eb2, 0x1eb2},
  {0x1eb4, 0x1eb4},
  {0x1eb6, 0x1eb6},
  {0x1eb8, 0x1eb8},
  {0x1eba, 0x1eba},
  {0x1ebc, 0x1ebc},
  {0x1ebe, 0x1ebe},
  {0x1ec0, 0x1ec0},
  {0x1ec2, 0x1ec2},
  {0x1ec4, 0x1ec4},
  {0x1ec6, 0x1ec6},
  {0x1ec8, 0x1ec8},
  {0x1eca, 0x1eca},
  {0x1ecc, 0x1ecc},
  {0x1ece, 0x1ece},
  {0x1ed0, 0x1ed0},
  {0x1ed2, 0x1ed2},
  {0x1ed4, 0x1ed4},
  {0x1ed6, 0x1ed6},
  {0x1ed8, 0x1ed8},
  {0x1eda, 0x1eda},
  {0x1edc, 0x1edc},
  {0x1ede, 0x1ede},
  {0x1ee0, 0x1ee0},
  {0x1ee2, 0x1ee2},
  {0x1ee4, 0x1ee4},
  {0x1ee6, 0x1ee6},
  {0x1ee8, 0x1ee8},
  {0x1eea, 0x1eea},
  {0x1eec, 0x1eec},
  {0x1eee, 0x1eee},
  {0x1ef0, 0x1ef0},
  {0x1ef2, 0x1ef2},
  {0x1ef4, 0x1ef4},
  {0x1ef6, 0x1ef6},
  {0x1ef8, 0x1ef8},
  {0x1efa, 0x1efa},
  {0x1efc, 0x1efc},
  {0x1efe, 0x1efe},
  {0x1f08, 0x1f0f},
  {0x1f18, 0x1f1d},
  {0x1f28, 0x1f2f},
  {0x1f38, 0x1f3f},
  {0x1f48, 0x1f4d},
  {0x1f59, 0x1f59},
  {0x1f5b, 0x1f5b},
  {0x1f5d, 0x1f5d},
  {0x1f5f, 0x1f5f},
  {0x1f68, 0x1f6f},
  {0x1fb8, 0x1fbb},
  {0x1fc8, 0x1fcb},
  {0x1fd8, 0x1fdb},
  {0x1fe8, 0x1fec},
  {0x1ff8, 0x1ffb},
  {0x2102, 0x2102},
  {0x2107, 0x2107},
  {0x210b, 0x210d},
  {0x2110, 0x2112},
  {0x2115, 0x2115},
  {0x2119, 0x211d},
  {0x2124, 0x2124},
  {0x2126, 0x2126},
  {0x2128, 0x2128},
  {0x212a, 0x212d},
  {0x2130, 0x2133},
  {0x213e, 0x213f},
  {0x2145, 0x2145},
  {0x2160, 0x216f},
  {0x2183, 0x2183},
  {0x24b6, 0x24cf},
  {0x2c00, 0x2c2f},
  {0x2c60, 0x2c60},
  {0x2c62, 0x2c64},
  {0x2c67, 0x2c67},
  {0x2c69, 0x2c69},
  {0x2c6b, 0x2c6b},
  {0x2c6d, 0x2c70},
  {0x2c72, 0x2c72},
  {0x2c75, 0x2c75},
  {0x2c7e, 0x2c80},
  {0x2c82, 0x2c82},
  {0x2c84, 0x2c84},
  {0x2c86, 0x2c86},
  {0x2c88, 0x2c88},
  {0x2c8a, 0x2c8a},
  {0x2c8c, 0x2c8c},
  {0x2c8e, 0x2c8e},
  {0x2c90, 0x2c90},
  {0x2c92, 0x2c92},
  {0x2c94, 0x2c94},
  {0x2c96, 0x2c96},
  {0x2c98, 0x2c98},
  {0x2c9a, 0x2c9a},
  {0x2c9c, 0x2c9c},
  {0x2c9e, 0x2c9e},
  {0x2ca0, 0x2ca0},
  {0x2ca2, 0x2ca2},
  {0x2ca4, 0x2ca4},
  {0x2ca6, 0x2ca6},
  {0x2ca8, 0x2ca8},
  {0x2caa, 0x2caa},
  {0x2cac, 0x2cac},
  {0x2cae, 0x2cae},
  {0x2cb0, 0x2cb0},
  {0x2cb2, 0x2cb2},
  {0x2cb4, 0x2cb4},
  {0x2cb6, 0x2cb6},
  {0x2cb8, 0x2cb8},
  {0x2cba, 0x2cba},
  {0x2cbc, 0x2cbc},
  {0x2cbe, 0x2cbe},
  {0x2cc0, 0x2cc0},
  {0x2cc2, 0x2cc2},
  {0x2cc4, 0x2cc4},
  {0x2cc6, 0x2cc6},
  {0x2cc8, 0x2cc8},
  {0x2cca, 0x2cca},
  {0x2ccc, 0x2ccc},
  {0x2cce, 0x2cce},
  {0x2cd0, 0x2cd0},
  {0x2cd2, 0x2cd2},
  {0x2cd4, 0x2cd4},
  {0x2cd6, 0x2cd6},
  {0x2cd8, 0x2cd8},
  {0x2cda, 0x2cda},
  {0x2cdc, 0x2cdc},
  {0x2cde, 0x2cde},
  {0x2ce0, 0x2ce0},
  {0x2ce2, 0x2ce2},
  {0x2ceb, 0x2ceb},
  {0x2ced, 0x2ced},
  {0x2cf2, 0x2cf2},
  {0xa640, 0xa640},
  {0xa642, 0xa642},
  {0xa644, 0xa644},
  {0xa646, 0xa646},
  {0xa648, 0xa648},
  {0xa64a, 0xa64a},
  {0xa64c, 0xa64c},
  {0xa64e, 0xa64e},
  {0xa650, 0xa650},
  {0xa652, 0xa652},
  {0xa654, 0xa654},
  {0xa656, 0xa656},
  {0xa658, 0xa658},
  {0xa65a, 0xa65a},
  {0xa65c, 0xa65c},
  {0xa65e, 0xa65e},
  {0xa660, 0xa660},
  {0xa662, 0xa662},
  {0xa664, 0xa664},
  {0xa666, 0xa666},
  {0xa668, 0xa668},
  {0xa66a, 0xa66a},
  {0xa66c, 0xa66c},
  {0xa680, 0xa680},
  {0xa682, 0xa682},
  {0xa684, 0xa684},
  {0xa686, 0xa686},
  {0xa688, 0xa688},
  {0xa68a, 0xa68a},
  {0xa68c, 0xa68c},
  {0xa68e, 0xa68e},
  {0xa690, 0xa690},
  {0xa692, 0xa692},
  {0xa694, 0xa694},
  {0xa696, 0xa696},
  {0xa698, 0xa698},
  {0xa69a, 0xa69a},
  {0xa722, 0xa722},
  {0xa724, 0xa724},
  {0xa726, 0xa726},
  {0xa728, 0xa728},
  {0xa72a, 0xa72a},
  {0xa72c, 0xa72c},
  {0xa72e, 0xa72e},
  {0xa732, 0xa732},
  {0xa734, 0xa734},
  {0xa736, 0xa736},
  {0xa738, 0xa738},
  {0xa73a, 0xa73a},
  {0xa73c, 0xa73c},
  {0xa73e, 0xa73e},
  {0xa740, 0xa740},
  {0xa742, 0xa742},
  {0xa744, 0xa744},
  {0xa746, 0xa746},
  {0xa748, 0xa748},
  {0xa74a, 0xa74a},
  {0xa74c, 0xa74c},
  {0xa74e, 0xa74e},
  {0xa750, 0xa750},
  {0xa752, 0xa752},
  {0xa754, 0xa754},
  {0xa756, 0xa756},
  {0xa758, 0xa758},
  {0xa75a, 0xa75a},
  {0xa75c, 0xa75c},
  {0xa75e, 0xa75e},
  {0xa760, 0xa760},
  {0xa762, 0xa762},
  {0xa764, 0xa764},
  {0xa766, 0xa766},
  {0xa768, 0xa768},
  {0xa76a, 0xa76a},
  {0xa76c, 0xa76c},
  {0xa76e, 0xa76e},
  {0xa779, 0xa779},
  {0xa77b, 0xa77b},
  {0xa77d, 0xa77e},
  {0xa780, 0xa780},
  {0xa782, 0xa782},
  {0xa784, 0xa784},
  {0xa786, 0xa786},
  {0xa78b, 0xa78b},
  {0xa78d, 0xa78d},
  {0xa790, 0xa790},
  {0xa792, 0xa792},
  {0xa796, 0xa796},
  {0xa798, 0xa798},
  {0xa79a, 0xa79a},
  {0xa79c, 0xa79c},
  {0xa79e, 0xa79e},
  {0xa7a0, 0xa7a0},
  {0xa7a2, 0xa7a2},
  {0xa7a4, 0xa7a4},
  {0xa7a6, 0xa7a6},
  {0xa7a8, 0xa7a8},
  {0xa7aa, 0xa7ae},
  {0xa7b0, 0xa7b4},
  {0xa7b6, 0xa7b6},
  {0xa7b8, 0xa7b8},
  {0xa7ba, 0xa7ba},
  {0xa7bc, 0xa7bc},
  {0xa7be, 0xa7be},
  {0xa7c0, 0xa7c0},
  {0xa7c2, 0xa7c2},
  {0xa7c4, 0xa7c7},
  {0xa7c9, 0xa7c9},
  {0xa7cb, 0xa7cc},
  {0xa7ce, 0xa7ce},
  {0xa7d0, 0xa7d0},
  {0xa7d2, 0xa7d2},
  {0xa7d4, 0xa7d4},
  {0xa7d6, 0xa7d6},
  {0xa7d8, 0xa7d8},
  {0xa7da, 0xa7da},
  {0xa7dc, 0xa7dc},
  {0xa7f5, 0xa7f5},
  {0xff21, 0xff3a},
  {0x10400, 0x10427},
  {0x104b0, 0x104d3},
  {0x10570, 0x1057a},
  {0x1057c, 0x1058a},
  {0x1058c, 0x10592},
  {0x10594, 0x10595},
  {0x10c80, 0x10cb2},
  {0x10d50, 0x10d65},
  {0x118a0, 0x118bf},
  {0x16e40, 0x16e5f},
  {0x16ea0, 0x16eb8},
  {0x1d400, 0x1d419},
  {0x1d434, 0x1d44d},
  {0x1d468, 0x1d481},
  {0x1d49c, 0x1d49c},
  {0x1d49e, 0x1d49f},
  {0x1d4a2, 0x1d4a2},
  {0x1d4a5, 0x1d4a6},
  {0x1d4a9, 0x1d4ac},
  {0x1d4ae, 0x1d4b5},
  {0x1d4d0, 0x1d4e9},
  {0x1d504, 0x1d505},
  {0x1d507, 0x1d50a},
  {0x1d50d, 0x1d514},
  {0x1d516, 0x1d51c},
  {0x1d538, 0x1d539},
  {0x1d53b, 0x1d53e},
  {0x1d540, 0x1d544},
  {0x1d546, 0x1d546},
  {0x1d54a, 0x1d550},
  {0x1d56c, 0x1d585},
  {0x1d5a0, 0x1d5b9},
  {0x1d5d4, 0x1d5ed},
  {0x1d608, 0x1d621},
  {0x1d63c, 0x1d655},
  {0x1d670, 0x1d689},
  {0x1d6a8, 0x1d6c0},
  {0x1d6e2, 0x1d6fa},
  {0x1d71c, 0x1d734},
  {0x1d756, 0x1d76e},
  {0x1d790, 0x1d7a8},
  {0x1d7ca, 0x1d7ca},
  {0x1e900, 0x1e921},
  {0x1f130, 0x1f149},
  {0x1f150, 0x1f169},
  {0x1f170, 0x1f189},
};
static const uint32_t prop_alphabetic[761][2] = {
  {0x41, 0x5a},
  {0x61, 0x7a},
  {0xaa, 0xaa},
  {0xb5, 0xb5},
  {0xba, 0xba},
  {0xc0, 0xd6},
  {0xd8, 0xf6},
  {0xf8, 0x2c1},
  {0x2c6, 0x2d1},
  {0x2e0, 0x2e4},
  {0x2ec, 0x2ec},
  {0x2ee, 0x2ee},
  {0x345, 0x345},
  {0x363, 0x374},
  {0x376, 0x377},
  {0x37a, 0x37d},
  {0x37f, 0x37f},
  {0x386, 0x386},
  {0x388, 0x38a},
  {0x38c, 0x38c},
  {0x38e, 0x3a1},
  {0x3a3, 0x3f5},
  {0x3f7, 0x481},
  {0x48a, 0x52f},
  {0x531, 0x556},
  {0x559, 0x559},
  {0x560, 0x588},
  {0x5b0, 0x5bd},
  {0x5bf, 0x5bf},
  {0x5c1, 0x5c2},
  {0x5c4, 0x5c5},
  {0x5c7, 0x5c7},
  {0x5d0, 0x5ea},
  {0x5ef, 0x5f2},
  {0x610, 0x61a},
  {0x620, 0x657},
  {0x659, 0x65f},
  {0x66e, 0x6d3},
  {0x6d5, 0x6dc},
  {0x6e1, 0x6e8},
  {0x6ed, 0x6ef},
  {0x6fa, 0x6fc},
  {0x6ff, 0x6ff},
  {0x710, 0x73f},
  {0x74d, 0x7b1},
  {0x7ca, 0x7ea},
  {0x7f4, 0x7f5},
  {0x7fa, 0x7fa},
  {0x800, 0x817},
  {0x81a, 0x82c},
  {0x840, 0x858},
  {0x860, 0x86a},
  {0x870, 0x887},
  {0x889, 0x88f},
  {0x897, 0x897},
  {0x8a0, 0x8c9},
  {0x8d4, 0x8df},
  {0x8e3, 0x8e9},
  {0x8f0, 0x93b},
  {0x93d, 0x94c},
  {0x94e, 0x950},
  {0x955, 0x963},
  {0x971, 0x983},
  {0x985, 0x98c},
  {0x98f, 0x990},
  {0x993, 0x9a8},
  {0x9aa, 0x9b0},
  {0x9b2, 0x9b2},
  {0x9b6, 0x9b9},
  {0x9bd, 0x9c4},
  {0x9c7, 0x9c8},
  {0x9cb, 0x9cc},
  {0x9ce, 0x9ce},
  {0x9d7, 0x9d7},
  {0x9dc, 0x9dd},
  {0x9df, 0x9e3},
  {0x9f0, 0x9f1},
  {0x9fc, 0x9fc},
  {0xa01, 0xa03},
  {0xa05, 0xa0a},
  {0xa0f, 0xa10},
  {0xa13, 0xa28},
  {0xa2a, 0xa30},
  {0xa32, 0xa33},
  {0xa35, 0xa36},
  {0xa38, 0xa39},
  {0xa3e, 0xa42},
  {0xa47, 0xa48},
  {0xa4b, 0xa4c},
  {0xa51, 0xa51},
  {0xa59, 0xa5c},
  {0xa5e, 0xa5e},
  {0xa70, 0xa75},
  {0xa81, 0xa83},
  {0xa85, 0xa8d},
  {0xa8f, 0xa91},
  {0xa93, 0xaa8},
  {0xaaa, 0xab0},
  {0xab2, 0xab3},
  {0xab5, 0xab9},
  {0xabd, 0xac5},
  {0xac7, 0xac9},
  {0xacb, 0xacc},
  {0xad0, 0xad0},
  {0xae0, 0xae3},
  {0xaf9, 0xafc},
  {0xb01, 0xb03},
  {0xb05, 0xb0c},
  {0xb0f, 0xb10},
  {0xb13, 0xb28},
  {0xb2a, 0xb30},
  {0xb32, 0xb33},
  {0xb35, 0xb39},
  {0xb3d, 0xb44},
  {0xb47, 0xb48},
  {0xb4b, 0xb4c},
  {0xb56, 0xb57},
  {0xb5c, 0xb5d},
  {0xb5f, 0xb63},
  {0xb71, 0xb71},
  {0xb82, 0xb83},
  {0xb85, 0xb8a},
  {0xb8e, 0xb90},
  {0xb92, 0xb95},
  {0xb99, 0xb9a},
  {0xb9c, 0xb9c},
  {0xb9e, 0xb9f},
  {0xba3, 0xba4},
  {0xba8, 0xbaa},
  {0xbae, 0xbb9},
  {0xbbe, 0xbc2},
  {0xbc6, 0xbc8},
  {0xbca, 0xbcc},
  {0xbd0, 0xbd0},
  {0xbd7, 0xbd7},
  {0xc00, 0xc0c},
  {0xc0e, 0xc10},
  {0xc12, 0xc28},
  {0xc2a, 0xc39},
  {0xc3d, 0xc44},
  {0xc46, 0xc48},
  {0xc4a, 0xc4c},
  {0xc55, 0xc56},
  {0xc58, 0xc5a},
  {0xc5c, 0xc5d},
  {0xc60, 0xc63},
  {0xc80, 0xc83},
  {0xc85, 0xc8c},
  {0xc8e, 0xc90},
  {0xc92, 0xca8},
  {0xcaa, 0xcb3},
  {0xcb5, 0xcb9},
  {0xcbd, 0xcc4},
  {0xcc6, 0xcc8},
  {0xcca, 0xccc},
  {0xcd5, 0xcd6},
  {0xcdc, 0xcde},
  {0xce0, 0xce3},
  {0xcf1, 0xcf3},
  {0xd00, 0xd0c},
  {0xd0e, 0xd10},
  {0xd12, 0xd3a},
  {0xd3d, 0xd44},
  {0xd46, 0xd48},
  {0xd4a, 0xd4c},
  {0xd4e, 0xd4e},
  {0xd54, 0xd57},
  {0xd5f, 0xd63},
  {0xd7a, 0xd7f},
  {0xd81, 0xd83},
  {0xd85, 0xd96},
  {0xd9a, 0xdb1},
  {0xdb3, 0xdbb},
  {0xdbd, 0xdbd},
  {0xdc0, 0xdc6},
  {0xdcf, 0xdd4},
  {0xdd6, 0xdd6},
  {0xdd8, 0xddf},
  {0xdf2, 0xdf3},
  {0xe01, 0xe3a},
  {0xe40, 0xe46},
  {0xe4d, 0xe4d},
  {0xe81, 0xe82},
  {0xe84, 0xe84},
  {0xe86, 0xe8a},
  {0xe8c, 0xea3},
  {0xea5, 0xea5},
  {0xea7, 0xeb9},
  {0xebb, 0xebd},
  {0xec0, 0xec4},
  {0xec6, 0xec6},
  {0xecd, 0xecd},
  {0xedc, 0xedf},
  {0xf00, 0xf00},
  {0xf40, 0xf47},
  {0xf49, 0xf6c},
  {0xf71, 0xf83},
  {0xf88, 0xf97},
  {0xf99, 0xfbc},
  {0x1000, 0x1036},
  {0x1038, 0x1038},
  {0x103b, 0x103f},
  {0x1050, 0x108f},
  {0x109a, 0x109d},
  {0x10a0, 0x10c5},
  {0x10c7, 0x10c7},
  {0x10cd, 0x10cd},
  {0x10d0, 0x10fa},
  {0x10fc, 0x1248},
  {0x124a, 0x124d},
  {0x1250, 0x1256},
  {0x1258, 0x1258},
  {0x125a, 0x125d},
  {0x1260, 0x1288},
  {0x128a, 0x128d},
  {0x1290, 0x12b0},
  {0x12b2, 0x12b5},
  {0x12b8, 0x12be},
  {0x12c0, 0x12c0},
  {0x12c2, 0x12c5},
  {0x12c8, 0x12d6},
  {0x12d8, 0x1310},
  {0x1312, 0x1315},
  {0x1318, 0x135a},
  {0x1380, 0x138f},
  {0x13a0, 0x13f5},
  {0x13f8, 0x13fd},
  {0x1401, 0x166c},
  {0x166f, 0x167f},
  {0x1681, 0x169a},
  {0x16a0, 0x16ea},
  {0x16ee, 0x16f8},
  {0x1700, 0x1713},
  {0x171f, 0x1733},
  {0x1740, 0x1753},
  {0x1760, 0x176c},
  {0x176e, 0x1770},
  {0x1772, 0x1773},
  {0x1780, 0x17b3},
  {0x17b6, 0x17c8},
  {0x17d7, 0x17d7},
  {0x17dc, 0x17dc},
  {0x1820, 0x1878},
  {0x1880, 0x18aa},
  {0x18b0, 0x18f5},
  {0x1900, 0x191e},
  {0x1920, 0x192b},
  {0x1930, 0x1938},
  {0x1950, 0x196d},
  {0x1970, 0x1974},
  {0x1980, 0x19ab},
  {0x19b0, 0x19c9},
  {0x1a00, 0x1a1b},
  {0x1a20, 0x1a5e},
  {0x1a61, 0x1a74},
  {0x1aa7, 0x1aa7},
  {0x1abf, 0x1ac0},
  {0x1acc, 0x1ace},
  {0x1b00, 0x1b33},
  {0x1b35, 0x1b43},
  {0x1b45, 0x1b4c},
  {0x1b80, 0x1ba9},
  {0x1bac, 0x1baf},
  {0x1bba, 0x1be5},
  {0x1be7, 0x1bf1},
  {0x1c00, 0x1c36},
  {0x1c4d, 0x1c4f},
  {0x1c5a, 0x1c7d},
  {0x1c80, 0x1c8a},
  {0x1c90, 0x1cba},
  {0x1cbd, 0x1cbf},
  {0x1ce9, 0x1cec},
  {0x1cee, 0x1cf3},
  {0x1cf5, 0x1cf6},
  {0x1cfa, 0x1cfa},
  {0x1d00, 0x1dbf},
  {0x1dd3, 0x1df4},
  {0x1e00, 0x1f15},
  {0x1f18, 0x1f1d},
  {0x1f20, 0x1f45},
  {0x1f48, 0x1f4d},
  {0x1f50, 0x1f57},
  {0x1f59, 0x1f59},
  {0x1f5b, 0x1f5b},
  {0x1f5d, 0x1f5d},
  {0x1f5f, 0x1f7d},
  {0x1f80, 0x1fb4},
  {0x1fb6, 0x1fbc},
  {0x1fbe, 0x1fbe},
  {0x1fc2, 0x1fc4},
  {0x1fc6, 0x1fcc},
  {0x1fd0, 0x1fd3},
  {0x1fd6, 0x1fdb},
  {0x1fe0, 0x1fec},
  {0x1ff2, 0x1ff4},
  {0x1ff6, 0x1ffc},
  {0x2071, 0x2071},
  {0x207f, 0x207f},
  {0x2090, 0x209c},
  {0x2102, 0x2102},
  {0x2107, 0x2107},
  {0x210a, 0x2113},
  {0x2115, 0x2115},
  {0x2119, 0x211d},
  {0x2124, 0x2124},
  {0x2126, 0x2126},
  {0x2128, 0x2128},
  {0x212a, 0x212d},
  {0x212f, 0x2139},
  {0x213c, 0x213f},
  {0x2145, 0x2149},
  {0x214e, 0x214e},
  {0x2160, 0x2188},
  {0x24b6, 0x24e9},
  {0x2c00, 0x2ce4},
  {0x2ceb, 0x2cee},
  {0x2cf2, 0x2cf3},
  {0x2d00, 0x2d25},
  {0x2d27, 0x2d27},
  {0x2d2d, 0x2d2d},
  {0x2d30, 0x2d67},
  {0x2d6f, 0x2d6f},
  {0x2d80, 0x2d96},
  {0x2da0, 0x2da6},
  {0x2da8, 0x2dae},
  {0x2db0, 0x2db6},
  {0x2db8, 0x2dbe},
  {0x2dc0, 0x2dc6},
  {0x2dc8, 0x2dce},
  {0x2dd0, 0x2dd6},
  {0x2dd8, 0x2dde},
  {0x2de0, 0x2dff},
  {0x2e2f, 0x2e2f},
  {0x3005, 0x3007},
  {0x3021, 0x3029},
  {0x3031, 0x3035},
  {0x3038, 0x303c},
  {0x3041, 0x3096},
  {0x309d, 0x309f},
  {0x30a1, 0x30fa},
  {0x30fc, 0x30ff},
  {0x3105, 0x312f},
  {0x3131, 0x318e},
  {0x31a0, 0x31bf},
  {0x31f0, 0x31ff},
  {0x3400, 0x4dbf},
  {0x4e00, 0xa48c},
  {0xa4d0, 0xa4fd},
  {0xa500, 0xa60c},
  {0xa610, 0xa61f},
  {0xa62a, 0xa62b},
  {0xa640, 0xa66e},
  {0xa674, 0xa67b},
  {0xa67f, 0xa6ef},
  {0xa717, 0xa71f},
  {0xa722, 0xa788},
  {0xa78b, 0xa7dc},
  {0xa7f1, 0xa805},
  {0xa807, 0xa827},
  {0xa840, 0xa873},
  {0xa880, 0xa8c3},
  {0xa8c5, 0xa8c5},
  {0xa8f2, 0xa8f7},
  {0xa8fb, 0xa8fb},
  {0xa8fd, 0xa8ff},
  {0xa90a, 0xa92a},
  {0xa930, 0xa952},
  {0xa960, 0xa97c},
  {0xa980, 0xa9b2},
  {0xa9b4, 0xa9bf},
  {0xa9cf, 0xa9cf},
  {0xa9e0, 0xa9ef},
  {0xa9fa, 0xa9fe},
  {0xaa00, 0xaa36},
  {0xaa40, 0xaa4d},
  {0xaa60, 0xaa76},
  {0xaa7a, 0xaabe},
  {0xaac0, 0xaac0},
  {0xaac2, 0xaac2},
  {0xaadb, 0xaadd},
  {0xaae0, 0xaaef},
  {0xaaf2, 0xaaf5},
  {0xab01, 0xab06},
  {0xab09, 0xab0e},
  {0xab11, 0xab16},
  {0xab20, 0xab26},
  {0xab28, 0xab2e},
  {0xab30, 0xab5a},
  {0xab5c, 0xab69},
  {0xab70, 0xabea},
  {0xac00, 0xd7a3},
  {0xd7b0, 0xd7c6},
  {0xd7cb, 0xd7fb},
  {0xf900, 0xfa6d},
  {0xfa70, 0xfad9},
  {0xfb00, 0xfb06},
  {0xfb13, 0xfb17},
  {0xfb1d, 0xfb28},
  {0xfb2a, 0xfb36},
  {0xfb38, 0xfb3c},
  {0xfb3e, 0xfb3e},
  {0xfb40, 0xfb41},
  {0xfb43, 0xfb44},
  {0xfb46, 0xfbb1},
  {0xfbd3, 0xfd3d},
  {0xfd50, 0xfd8f},
  {0xfd92, 0xfdc7},
  {0xfdf0, 0xfdfb},
  {0xfe70, 0xfe74},
  {0xfe76, 0xfefc},
  {0xff21, 0xff3a},
  {0xff41, 0xff5a},
  {0xff66, 0xffbe},
  {0xffc2, 0xffc7},
  {0xffca, 0xffcf},
  {0xffd2, 0xffd7},
  {0xffda, 0xffdc},
  {0x10000, 0x1000b},
  {0x1000d, 0x10026},
  {0x10028, 0x1003a},
  {0x1003c, 0x1003d},
  {0x1003f, 0x1004d},
  {0x10050, 0x1005d},
  {0x10080, 0x100fa},
  {0x10140, 0x10174},
  {0x10280, 0x1029c},
  {0x102a0, 0x102d0},
  {0x10300, 0x1031f},
  {0x1032d, 0x1034a},
  {0x10350, 0x1037a},
  {0x10380, 0x1039d},
  {0x103a0, 0x103c3},
  {0x103c8, 0x103cf},
  {0x103d1, 0x103d5},
  {0x10400, 0x1049d},
  {0x104b0, 0x104d3},
  {0x104d8, 0x104fb},
  {0x10500, 0x10527},
  {0x10530, 0x10563},
  {0x10570, 0x1057a},
  {0x1057c, 0x1058a},
  {0x1058c, 0x10592},
  {0x10594, 0x10595},
  {0x10597, 0x105a1},
  {0x105a3, 0x105b1},
  {0x105b3, 0x105b9},
  {0x105bb, 0x105bc},
  {0x105c0, 0x105f3},
  {0x10600, 0x10736},
  {0x10740, 0x10755},
  {0x10760, 0x10767},
  {0x10780, 0x10785},
  {0x10787, 0x107b0},
  {0x107b2, 0x107ba},
  {0x10800, 0x10805},
  {0x10808, 0x10808},
  {0x1080a, 0x10835},
  {0x10837, 0x10838},
  {0x1083c, 0x1083c},
  {0x1083f, 0x10855},
  {0x10860, 0x10876},
  {0x10880, 0x1089e},
  {0x108e0, 0x108f2},
  {0x108f4, 0x108f5},
  {0x10900, 0x10915},
  {0x10920, 0x10939},
  {0x10940, 0x10959},
  {0x10980, 0x109b7},
  {0x109be, 0x109bf},
  {0x10a00, 0x10a03},
  {0x10a05, 0x10a06},
  {0x10a0c, 0x10a13},
  {0x10a15, 0x10a17},
  {0x10a19, 0x10a35},
  {0x10a60, 0x10a7c},
  {0x10a80, 0x10a9c},
  {0x10ac0, 0x10ac7},
  {0x10ac9, 0x10ae4},
  {0x10b00, 0x10b35},
  {0x10b40, 0x10b55},
  {0x10b60, 0x10b72},
  {0x10b80, 0x10b91},
  {0x10c00, 0x10c48},
  {0x10c80, 0x10cb2},
  {0x10cc0, 0x10cf2},
  {0x10d00, 0x10d27},
  {0x10d4a, 0x10d65},
  {0x10d69, 0x10d69},
  {0x10d6f, 0x10d85},
  {0x10e80, 0x10ea9},
  {0x10eab, 0x10eac},
  {0x10eb0, 0x10eb1},
  {0x10ec2, 0x10ec7},
  {0x10efa, 0x10efc},
  {0x10f00, 0x10f1c},
  {0x10f27, 0x10f27},
  {0x10f30, 0x10f45},
  {0x10f70, 0x10f81},
  {0x10fb0, 0x10fc4},
  {0x10fe0, 0x10ff6},
  {0x11000, 0x11045},
  {0x11071, 0x11075},
  {0x11080, 0x110b8},
  {0x110c2, 0x110c2},
  {0x110d0, 0x110e8},
  {0x11100, 0x11132},
  {0x11144, 0x11147},
  {0x11150, 0x11172},
  {0x11176, 0x11176},
  {0x11180, 0x111bf},
  {0x111c1, 0x111c4},
  {0x111ce, 0x111cf},
  {0x111da, 0x111da},
  {0x111dc, 0x111dc},
  {0x11200, 0x11211},
  {0x11213, 0x11234},
  {0x11237, 0x11237},
  {0x1123e, 0x11241},
  {0x11280, 0x11286},
  {0x11288, 0x11288},
  {0x1128a, 0x1128d},
  {0x1128f, 0x1129d},
  {0x1129f, 0x112a8},
  {0x112b0, 0x112e8},
  {0x11300, 0x11303},
  {0x11305, 0x1130c},
  {0x1130f, 0x11310},
  {0x11313, 0x11328},
  {0x1132a, 0x11330},
  {0x11332, 0x11333},
  {0x11335, 0x11339},
  {0x1133d, 0x11344},
  {0x11347, 0x11348},
  {0x1134b, 0x1134c},
  {0x11350, 0x11350},
  {0x11357, 0x11357},
  {0x1135d, 0x11363},
  {0x11380, 0x11389},
  {0x1138b, 0x1138b},
  {0x1138e, 0x1138e},
  {0x11390, 0x113b5},
  {0x113b7, 0x113c0},
  {0x113c2, 0x113c2},
  {0x113c5, 0x113c5},
  {0x113c7, 0x113ca},
  {0x113cc, 0x113cd},
  {0x113d1, 0x113d1},
  {0x113d3, 0x113d3},
  {0x11400, 0x11441},
  {0x11443, 0x11445},
  {0x11447, 0x1144a},
  {0x1145f, 0x11461},
  {0x11480, 0x114c1},
  {0x114c4, 0x114c5},
  {0x114c7, 0x114c7},
  {0x11580, 0x115b5},
  {0x115b8, 0x115be},
  {0x115d8, 0x115dd},
  {0x11600, 0x1163e},
  {0x11640, 0x11640},
  {0x11644, 0x11644},
  {0x11680, 0x116b5},
  {0x116b8, 0x116b8},
  {0x11700, 0x1171a},
  {0x1171d, 0x1172a},
  {0x11740, 0x11746},
  {0x11800, 0x11838},
  {0x118a0, 0x118df},
  {0x118ff, 0x11906},
  {0x11909, 0x11909},
  {0x1190c, 0x11913},
  {0x11915, 0x11916},
  {0x11918, 0x11935},
  {0x11937, 0x11938},
  {0x1193b, 0x1193c},
  {0x1193f, 0x11942},
  {0x119a0, 0x119a7},
  {0x119aa, 0x119d7},
  {0x119da, 0x119df},
  {0x119e1, 0x119e1},
  {0x119e3, 0x119e4},
  {0x11a00, 0x11a32},
  {0x11a35, 0x11a3e},
  {0x11a50, 0x11a97},
  {0x11a9d, 0x11a9d},
  {0x11ab0, 0x11af8},
  {0x11b60, 0x11b67},
  {0x11bc0, 0x11be0},
  {0x11c00, 0x11c08},
  {0x11c0a, 0x11c36},
  {0x11c38, 0x11c3e},
  {0x11c40, 0x11c40},
  {0x11c72, 0x11c8f},
  {0x11c92, 0x11ca7},
  {0x11ca9, 0x11cb6},
  {0x11d00, 0x11d06},
  {0x11d08, 0x11d09},
  {0x11d0b, 0x11d36},
  {0x11d3a, 0x11d3a},
  {0x11d3c, 0x11d3d},
  {0x11d3f, 0x11d41},
  {0x11d43, 0x11d43},
  {0x11d46, 0x11d47},
  {0x11d60, 0x11d65},
  {0x11d67, 0x11d68},
  {0x11d6a, 0x11d8e},
  {0x11d90, 0x11d91},
  {0x11d93, 0x11d96},
  {0x11d98, 0x11d98},
  {0x11db0, 0x11ddb},
  {0x11ee0, 0x11ef6},
  {0x11f00, 0x11f10},
  {0x11f12, 0x11f3a},
  {0x11f3e, 0x11f40},
  {0x11fb0, 0x11fb0},
  {0x12000, 0x12399},
  {0x12400, 0x1246e},
  {0x12480, 0x12543},
  {0x12f90, 0x12ff0},
  {0x13000, 0x1342f},
  {0x13441, 0x13446},
  {0x13460, 0x143fa},
  {0x14400, 0x14646},
  {0x16100, 0x1612e},
  {0x16800, 0x16a38},
  {0x16a40, 0x16a5e},
  {0x16a70, 0x16abe},
  {0x16ad0, 0x16aed},
  {0x16b00, 0x16b2f},
  {0x16b40, 0x16b43},
  {0x16b63, 0x16b77},
  {0x16b7d, 0x16b8f},
  {0x16d40, 0x16d6c},
  {0x16e40, 0x16e7f},
  {0x16ea0, 0x16eb8},
  {0x16ebb, 0x16ed3},
  {0x16f00, 0x16f4a},
  {0x16f4f, 0x16f87},
  {0x16f8f, 0x16f9f},
  {0x16fe0, 0x16fe1},
  {0x16fe3, 0x16fe3},
  {0x16ff0, 0x16ff6},
  {0x17000, 0x18cd5},
  {0x18cff, 0x18d1e},
  {0x18d80, 0x18df2},
  {0x1aff0, 0x1aff3},
  {0x1aff5, 0x1affb},
  {0x1affd, 0x1affe},
  {0x1b000, 0x1b122},
  {0x1b132, 0x1b132},
  {0x1b150, 0x1b152},
  {0x1b155, 0x1b155},
  {0x1b164, 0x1b167},
  {0x1b170, 0x1b2fb},
  {0x1bc00, 0x1bc6a},
  {0x1bc70, 0x1bc7c},
  {0x1bc80, 0x1bc88},
  {0x1bc90, 0x1bc99},
  {0x1bc9e, 0x1bc9e},
  {0x1d400, 0x1d454},
  {0x1d456, 0x1d49c},
  {0x1d49e, 0x1d49f},
  {0x1d4a2, 0x1d4a2},
  {0x1d4a5, 0x1d4a6},
  {0x1d4a9, 0x1d4ac},
  {0x1d4ae, 0x1d4b9},
  {0x1d4bb, 0x1d4bb},
  {0x1d4bd, 0x1d4c3},
  {0x1d4c5, 0x1d505},
  {0x1d507, 0x1d50a},
  {0x1d50d, 0x1d514},
  {0x1d516, 0x1d51c},
  {0x1d51e, 0x1d539},
  {0x1d53b, 0x1d53e},
  {0x1d540, 0x1d544},
  {0x1d546, 0x1d546},
  {0x1d54a, 0x1d550},
  {0x1d552, 0x1d6a5},
  {0x1d6a8, 0x1d6c0},
  {0x1d6c2, 0x1d6da},
  {0x1d6dc, 0x1d6fa},
  {0x1d6fc, 0x1d714},
  {0x1d716, 0x1d734},
  {0x1d736, 0x1d74e},
  {0x1d750, 0x1d76e},
  {0x1d770, 0x1d788},
  {0x1d78a, 0x1d7a8},
  {0x1d7aa, 0x1d7c2},
  {0x1d7c4, 0x1d7cb},
  {0x1df00, 0x1df1e},
  {0x1df25, 0x1df2a},
  {0x1e000, 0x1e006},
  {0x1e008, 0x1e018},
  {0x1e01b, 0x1e021},
  {0x1e023, 0x1e024},
  {0x1e026, 0x1e02a},
  {0x1e030, 0x1e06d},
  {0x1e08f, 0x1e08f},
  {0x1e100, 0x1e12c},
  {0x1e137, 0x1e13d},
  {0x1e14e, 0x1e14e},
  {0x1e290, 0x1e2ad},
  {0x1e2c0, 0x1e2eb},
  {0x1e4d0, 0x1e4eb},
  {0x1e5d0, 0x1e5ed},
  {0x1e5f0, 0x1e5f0},
  {0x1e6c0, 0x1e6de},
  {0x1e6e0, 0x1e6f5},
  {0x1e6fe, 0x1e6ff},
  {0x1e7e0, 0x1e7e6},
  {0x1e7e8, 0x1e7eb},
  {0x1e7ed, 0x1e7ee},
  {0x1e7f0, 0x1e7fe},
  {0x1e800, 0x1e8c4},
  {0x1e900, 0x1e943},
  {0x1e947, 0x1e947},
  {0x1e94b, 0x1e94b},
  {0x1ee00, 0x1ee03},
  {0x1ee05, 0x1ee1f},
  {0x1ee21, 0x1ee22},
  {0x1ee24, 0x1ee24},
  {0x1ee27, 0x1ee27},
  {0x1ee29, 0x1ee32},
  {0x1ee34, 0x1ee37},
  {0x1ee39, 0x1ee39},
  {0x1ee3b, 0x1ee3b},
  {0x1ee42, 0x1ee42},
  {0x1ee47, 0x1ee47},
  {0x1ee49, 0x1ee49},
  {0x1ee4b, 0x1ee4b},
  {0x1ee4d, 0x1ee4f},
  {0x1ee51, 0x1ee52},
  {0x1ee54, 0x1ee54},
  {0x1ee57, 0x1ee57},
  {0x1ee59, 0x1ee59},
  {0x1ee5b, 0x1ee5b},
  {0x1ee5d, 0x1ee5d},
  {0x1ee5f, 0x1ee5f},
  {0x1ee61, 0x1ee62},
  {0x1ee64, 0x1ee64},
  {0x1ee67, 0x1ee6a},
  {0x1ee6c, 0x1ee72},
  {0x1ee74, 0x1ee77},
  {0x1ee79, 0x1ee7c},
  {0x1ee7e, 0x1ee7e},
  {0x1ee80, 0x1ee89},
  {0x1ee8b, 0x1ee9b},
  {0x1eea1, 0x1eea3},
  {0x1eea5, 0x1eea9},
  {0x1eeab, 0x1eebb},
  {0x1f130, 0x1f149},
  {0x1f150, 0x1f169},
  {0x1f170, 0x1f189},
  {0x20000, 0x2a6df},
  {0x2a700, 0x2b81d},
  {0x2b820, 0x2cead},
  {0x2ceb0, 0x2ebe0},
  {0x2ebf0, 0x2ee5d},
  {0x2f800, 0x2fa1d},
  {0x30000, 0x3134a},
  {0x31350, 0x33479},
};
static const uint32_t prop_numeric[146][2] = {
  {0x30, 0x39},
  {0xb2, 0xb3},
  {0xb9, 0xb9},
  {0xbc, 0xbe},
  {0x660, 0x669},
  {0x6f0, 0x6f9},
  {0x7c0, 0x7c9},
  {0x966, 0x96f},
  {0x9e6, 0x9ef},
  {0x9f4, 0x9f9},
  {0xa66, 0xa6f},
  {0xae6, 0xaef},
  {0xb66, 0xb6f},
  {0xb72, 0xb77},
  {0xbe6, 0xbf2},
  {0xc66, 0xc6f},
  {0xc78, 0xc7e},
  {0xce6, 0xcef},
  {0xd58, 0xd5e},
  {0xd66, 0xd78},
  {0xde6, 0xdef},
  {0xe50, 0xe59},
  {0xed0, 0xed9},
  {0xf20, 0xf33},
  {0x1040, 0x1049},
  {0x1090, 0x1099},
  {0x1369, 0x137c},
  {0x16ee, 0x16f0},
  {0x17e0, 0x17e9},
  {0x17f0, 0x17f9},
  {0x1810, 0x1819},
  {0x1946, 0x194f},
  {0x19d0, 0x19da},
  {0x1a80, 0x1a89},
  {0x1a90, 0x1a99},
  {0x1b50, 0x1b59},
  {0x1bb0, 0x1bb9},
  {0x1c40, 0x1c49},
  {0x1c50, 0x1c59},
  {0x2070, 0x2070},
  {0x2074, 0x2079},
  {0x2080, 0x2089},
  {0x2150, 0x2182},
  {0x2185, 0x2189},
  {0x2460, 0x249b},
  {0x24ea, 0x24ff},
  {0x2776, 0x2793},
  {0x2cfd, 0x2cfd},
  {0x3007, 0x3007},
  {0x3021, 0x3029},
  {0x3038, 0x303a},
  {0x3192, 0x3195},
  {0x3220, 0x3229},
  {0x3248, 0x324f},
  {0x3251, 0x325f},
  {0x3280, 0x3289},
  {0x32b1, 0x32bf},
  {0xa620, 0xa629},
  {0xa6e6, 0xa6ef},
  {0xa830, 0xa835},
  {0xa8d0, 0xa8d9},
  {0xa900, 0xa909},
  {0xa9d0, 0xa9d9},
  {0xa9f0, 0xa9f9},
  {0xaa50, 0xaa59},
  {0xabf0, 0xabf9},
  {0xff10, 0xff19},
  {0x10107, 0x10133},
  {0x10140, 0x10178},
  {0x1018a, 0x1018b},
  {0x102e1, 0x102fb},
  {0x10320, 0x10323},
  {0x10341, 0x10341},
  {0x1034a, 0x1034a},
  {0x103d1, 0x103d5},
  {0x104a0, 0x104a9},
  {0x10858, 0x1085f},
  {0x10879, 0x1087f},
  {0x108a7, 0x108af},
  {0x108fb, 0x108ff},
  {0x10916, 0x1091b},
  {0x109bc, 0x109bd},
  {0x109c0, 0x109cf},
  {0x109d2, 0x109ff},
  {0x10a40, 0x10a48},
  {0x10a7d, 0x10a7e},
  {0x10a9d, 0x10a9f},
  {0x10aeb, 0x10aef},
  {0x10b58, 0x10b5f},
  {0x10b78, 0x10b7f},
  {0x10ba9, 0x10baf},
  {0x10cfa, 0x10cff},
  {0x10d30, 0x10d39},
  {0x10d40, 0x10d49},
  {0x10e60, 0x10e7e},
  {0x10f1d, 0x10f26},
  {0x10f51, 0x10f54},
  {0x10fc5, 0x10fcb},
  {0x11052, 0x1106f},
  {0x110f0, 0x110f9},
  {0x11136, 0x1113f},
  {0x111d0, 0x111d9},
  {0x111e1, 0x111f4},
  {0x112f0, 0x112f9},
  {0x11450, 0x11459},
  {0x114d0, 0x114d9},
  {0x11650, 0x11659},
  {0x116c0, 0x116c9},
  {0x116d0, 0x116e3},
  {0x11730, 0x1173b},
  {0x118e0, 0x118f2},
  {0x11950, 0x11959},
  {0x11bf0, 0x11bf9},
  {0x11c50, 0x11c6c},
  {0x11d50, 0x11d59},
  {0x11da0, 0x11da9},
  {0x11de0, 0x11de9},
  {0x11f50, 0x11f59},
  {0x11fc0, 0x11fd4},
  {0x12400, 0x1246e},
  {0x16130, 0x16139},
  {0x16a60, 0x16a69},
  {0x16ac0, 0x16ac9},
  {0x16b50, 0x16b59},
  {0x16b5b, 0x16b61},
  {0x16d70, 0x16d79},
  {0x16e80, 0x16e96},
  {0x16ff4, 0x16ff6},
  {0x1ccf0, 0x1ccf9},
  {0x1d2c0, 0x1d2d3},
  {0x1d2e0, 0x1d2f3},
  {0x1d360, 0x1d378},
  {0x1d7ce, 0x1d7ff},
  {0x1e140, 0x1e149},
  {0x1e2f0, 0x1e2f9},
  {0x1e4f0, 0x1e4f9},
  {0x1e5f1, 0x1e5fa},
  {0x1e8c7, 0x1e8cf},
  {0x1e950, 0x1e959},
  {0x1ec71, 0x1ecab},
  {0x1ecad, 0x1ecaf},
  {0x1ecb1, 0x1ecb4},
  {0x1ed01, 0x1ed2d},
  {0x1ed2f, 0x1ed3d},
  {0x1f100, 0x1f10c},
  {0x1fbf0, 0x1fbf9},
};
// END CASE TABLES

// The entry for `c` in a case table, or 0.
static const uint32_t *case_entry(const uint32_t (*t)[4], size_t n, uint32_t c) {
  size_t lo = 0, hi = n;
  while (lo < hi) {
    size_t mid = (lo + hi) / 2;
    if (t[mid][0] == c) return t[mid];
    if (t[mid][0] < c) lo = mid + 1;
    else hi = mid;
  }
  return 0;
}

// Every character mapped to upper or lower case, with Unicode's full
// mappings (`ß` becomes `SS`), as the interpreter does.
void rain_str_case(RainStr *out, const RainStr *s, int32_t upper) {
  Buf b = {0};
  const unsigned char *p = (const unsigned char *)s->ptr;
  int64_t i = 0;
  while (i < s->len) {
    uint32_t c = p[i];
    int64_t k = 1;
    // Bounded as decode_utf8 is.
    int64_t need = c < 0xC0 ? 1 : c < 0xE0 ? 2 : c < 0xF0 ? 3 : 4;
    if (need > s->len - i) {
      c = 0xFFFD;
      k = s->len - i;
    } else if (c >= 0xF0) {
      c = ((c & 0x07) << 18) | ((p[i + 1] & 0x3Fu) << 12) | ((p[i + 2] & 0x3Fu) << 6) | (p[i + 3] & 0x3Fu);
      k = 4;
    } else if (c >= 0xE0) {
      c = ((c & 0x0F) << 12) | ((p[i + 1] & 0x3Fu) << 6) | (p[i + 2] & 0x3Fu);
      k = 3;
    } else if (c >= 0xC0) {
      c = ((c & 0x1F) << 6) | (p[i + 1] & 0x3Fu);
      k = 2;
    }
    i += k;
    if (c < 0x80) {
      if (upper && c >= 'a' && c <= 'z') c -= 32;
      if (!upper && c >= 'A' && c <= 'Z') c += 32;
      char ch = (char)c;
      buf_add(&b, &ch, 1);
      continue;
    }
    const uint32_t *e = upper ? case_entry(case_upper, sizeof case_upper / sizeof case_upper[0], c)
                              : case_entry(case_lower, sizeof case_lower / sizeof case_lower[0], c);
    if (!e) {
      add_utf8(&b, c);
      continue;
    }
    for (int j = 1; j < 4 && e[j]; j++) add_utf8(&b, e[j]);
  }
  buf_into(&b, out);
}

// A character mapped to upper or lower case, when it maps to exactly one
// (else itself).
int32_t rain_char_case(int32_t c, int32_t upper) {
  if (c < 0x80) {
    if (upper && c >= 'a' && c <= 'z') return c - 32;
    if (!upper && c >= 'A' && c <= 'Z') return c + 32;
    return c;
  }
  const uint32_t *e = upper ? case_entry(case_upper, sizeof case_upper / sizeof case_upper[0], (uint32_t)c)
                            : case_entry(case_lower, sizeof case_lower / sizeof case_lower[0], (uint32_t)c);
  return e && e[2] == 0 ? (int32_t)e[1] : c;
}

// Whether a character has a property (0 lowercase, 1 uppercase, 2
// alphabetic, 3 numeric), from the generated ranges: `Char#lowercase?`,
// `uppercase?`, `letter?`, `number?`.
int32_t rain_char_prop(int32_t c, int32_t which) {
  const uint32_t(*t)[2];
  size_t n;
  switch (which) {
  case 0: t = prop_lowercase; n = sizeof prop_lowercase / sizeof prop_lowercase[0]; break;
  case 1: t = prop_uppercase; n = sizeof prop_uppercase / sizeof prop_uppercase[0]; break;
  case 2: t = prop_alphabetic; n = sizeof prop_alphabetic / sizeof prop_alphabetic[0]; break;
  default: t = prop_numeric; n = sizeof prop_numeric / sizeof prop_numeric[0]; break;
  }
  uint32_t u = (uint32_t)c;
  size_t lo = 0, hi = n;
  while (lo < hi) {
    size_t mid = lo + (hi - lo) / 2;
    if (t[mid][1] < u) {
      lo = mid + 1;
    } else if (t[mid][0] > u) {
      hi = mid;
    } else {
      return 1;
    }
  }
  return 0;
}

// ----- numbers to text -----

static void add_int(Buf *b, int64_t v) {
  char t[24];
  int i = 24;
  uint64_t u = v < 0 ? (uint64_t)0 - (uint64_t)v : (uint64_t)v;
  do {
    t[--i] = (char)('0' + u % 10);
    u /= 10;
  } while (u);
  if (v < 0) t[--i] = '-';
  buf_add(b, t + i, (size_t)(24 - i));
}

// An integer of the type `code` names (its width, plus 256 if unsigned),
// widened to 64 bits: only a `UInt64` past `Int64`'s range reads differently.
static void add_tint(Buf *b, int64_t v, int32_t code) {
  if (code == 64 + 256 && v < 0) {
    char t[24];
    int i = 24;
    uint64_t u = (uint64_t)v;
    do {
      t[--i] = (char)('0' + u % 10);
      u /= 10;
    } while (u);
    buf_add(b, t + i, (size_t)(24 - i));
    return;
  }
  add_int(b, v);
}

void rain_int_to_s(RainStr *out, int64_t v, int32_t code) {
  // Digits on the stack, then a string of exactly their size.
  char t[24];
  int i = 24;
  int neg = v < 0 && code != 64 + 256;
  uint64_t u = neg ? (uint64_t)0 - (uint64_t)v : (uint64_t)v;
  do {
    t[--i] = (char)('0' + u % 10);
    u /= 10;
  } while (u);
  if (neg) t[--i] = '-';
  str_from(out, t + i, (size_t)(24 - i));
}

// The digits of the decimal of at most 15 that reads back as `a`, if there
// is one (as there is for most numbers people write), and its exponent;
// returns 15, how many digits needn't be tried any more. For
// 1e-7 <= a < 1e15.
//
// Two decimals of 15 digits never read back as the same double, so it's
// the shortest once its trailing zeros are dropped, and it can only be `a`
// scaled to 15 digits and rounded: the scale is a power of ten a double
// holds exactly, so the product is off by less than a quarter. Dividing
// two exact doubles rounds as reading the decimal does.
static int short_digits(double a, char *digits, int *nd, int *exp) {
  static const double tens[] = {1e0,  1e1,  1e2,  1e3,  1e4,  1e5,  1e6,  1e7,
                                1e8,  1e9,  1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
                                1e16, 1e17, 1e18, 1e19, 1e20, 1e21, 1e22};
  int k = 21;  // digits after the point: a * 10^k < 1e15
  while (k > 0 && a * tens[k] >= 1e15) k--;
  int64_t m = (int64_t)llrint(a * tens[k]);
  if ((double)m / tens[k] != a) return 15;
  char t[24];
  int n = 0;
  for (; m > 0; m /= 10) t[n++] = (char)('0' + m % 10);
  for (int i = 0; i < n; i++) digits[i] = t[n - 1 - i];
  *nd = n;
  *exp = n - 1 - k;
  return 15;
}

// `Float64#to_s`, as in crates/driver/src/float.rs: the shortest digits that
// read back as the same value, always with `.0` or a fraction, and
// scientific notation outside 1e-4 <= |x| < 1e16.
static void add_float(Buf *b, double v) {
  if (isnan(v)) {
    buf_cstr(b, "NaN");
    return;
  }
  if (isinf(v)) {
    buf_cstr(b, v > 0 ? "Infinity" : "-Infinity");
    return;
  }
  if (v == 0) {
    buf_cstr(b, signbit(v) ? "-0.0" : "0.0");
    return;
  }
  double a = fabs(v);
  char digits[24];
  int nd = 0;
  int exp = 0;
  int tried = 0;
  if (a >= 1e-7 && a < 1e15) tried = short_digits(a, digits, &nd, &exp);
  if (nd == 0) {
    char e[40];
    for (int p = tried; p < 17; p++) {
      snprintf(e, sizeof e, "%.*e", p, a);
      if (strtod(e, 0) == a) break;
    }
    // e is like "1.2345e+03": collect the digits and the exponent.
    char *s = e;
    for (; *s && *s != 'e'; s++)
      if (*s >= '0' && *s <= '9') digits[nd++] = *s;
    exp = atoi(s + 1);
  }
  // Drop trailing zeros of the mantissa (Rust's shortest form has none).
  while (nd > 1 && digits[nd - 1] == '0') nd--;
  if (v < 0) buf_cstr(b, "-");
  if (exp >= -4 && exp < 16) {
    int point = exp + 1;
    if (point <= 0) {
      buf_cstr(b, "0.");
      for (int i = 0; i < -point; i++) buf_cstr(b, "0");
      buf_add(b, digits, (size_t)nd);
    } else if (point >= nd) {
      buf_add(b, digits, (size_t)nd);
      for (int i = 0; i < point - nd; i++) buf_cstr(b, "0");
      buf_cstr(b, ".0");
    } else {
      buf_add(b, digits, (size_t)point);
      buf_cstr(b, ".");
      buf_add(b, digits + point, (size_t)(nd - point));
    }
  } else {
    buf_add(b, digits, 1);
    buf_cstr(b, ".");
    if (nd > 1)
      buf_add(b, digits + 1, (size_t)(nd - 1));
    else
      buf_cstr(b, "0");
    char t[16];
    int n = snprintf(t, sizeof t, "e%c%d", exp < 0 ? '-' : '+', exp < 0 ? -exp : exp);
    buf_add(b, t, (size_t)n);
  }
}

void rain_float_to_s(RainStr *out, double v) {
  Buf b = {0};
  add_float(&b, v);
  buf_into(&b, out);
}

// `Float32#to_s`: the shortest digits that read back as the same Float32,
// laid out as `add_float` does (crates/driver/src/float.rs, `to_s32`).
static void add_float32(Buf *b, float v) {
  if (isnan(v) || isinf(v) || v == 0) {
    add_float(b, v);
    return;
  }
  float a = fabsf(v);
  char e[40];
  for (int p = 0; p < 9; p++) {
    snprintf(e, sizeof e, "%.*e", p, (double)a);
    if (strtof(e, 0) == a) break;
  }
  // The shortest digits, as a double that prints with exactly them.
  double d = strtod(e, 0);
  add_float(b, v < 0 ? -d : d);
}

void rain_float32_to_s(RainStr *out, float v) {
  Buf b = {0};
  add_float32(&b, v);
  buf_into(&b, out);
}

// `{:?}` of a Rust string, as the interpreter shows string values.
static void add_debug_str(Buf *b, const char *s, size_t n) {
  buf_cstr(b, "\"");
  for (size_t i = 0; i < n; i++) {
    unsigned char c = (unsigned char)s[i];
    switch (c) {
      case '"': buf_cstr(b, "\\\""); break;
      case '\\': buf_cstr(b, "\\\\"); break;
      case '\n': buf_cstr(b, "\\n"); break;
      case '\r': buf_cstr(b, "\\r"); break;
      case '\t': buf_cstr(b, "\\t"); break;
      case 0: buf_cstr(b, "\\0"); break;
      default:
        if (c < 0x20 || c == 0x7f) {
          char t[12];
          int k = snprintf(t, sizeof t, "\\u{%x}", c);
          buf_add(b, t, (size_t)k);
        } else {
          buf_add(b, (const char *)&c, 1);
        }
    }
  }
  buf_cstr(b, "\"");
}

// ----- floats to integers -----

// Truncates toward zero, or returns 0 in *ok if the value doesn't fit.
// Matches the interpreter: NaN and values whose truncation is outside
// [min, max] (compared as floats) fail; the rest saturate like Rust's `as`.
int64_t rain_float_to_i64(double a, int32_t *ok) {
  double t = trunc(a);
  // INT64_MAX isn't a double: the first one past it is 2^63 itself.
  if (isnan(a) || t < (double)INT64_MIN || t >= 9223372036854775808.0) {
    *ok = 0;
    return 0;
  }
  *ok = 1;
  return (int64_t)t;
}

int32_t rain_float_to_i32(double a, int32_t *ok) {
  double t = trunc(a);
  if (isnan(a) || t < (double)INT32_MIN || t > (double)INT32_MAX) {
    *ok = 0;
    return 0;
  }
  *ok = 1;
  return (int32_t)t;
}

// The value of a 64-bit-widened integer of type `code`, in 128 bits.
static __int128 wide(int64_t v, int32_t code) {
  return code == 64 + 256 ? (__int128)(uint64_t)v : (__int128)v;
}

// The range of the integer type `code`.
static void int_range(int32_t code, __int128 *lo, __int128 *hi) {
  int bits = code & 255;
  if (code & 256) {
    *lo = 0;
    *hi = ((__int128)1 << bits) - 1;
  } else {
    *lo = -((__int128)1 << (bits - 1));
    *hi = ((__int128)1 << (bits - 1)) - 1;
  }
}

// `v` wrapped to the width of `code`, as two's complement does.
static __int128 wrap_to(__int128 v, int32_t code) {
  int bits = code & 255;
  unsigned __int128 m = (unsigned __int128)v & ((((unsigned __int128)1) << bits) - 1);
  if (!(code & 256) && m >= ((unsigned __int128)1 << (bits - 1)))
    return (__int128)m - ((__int128)1 << bits);
  return (__int128)m;
}

// `a ** b` for b >= 0, or 0 in *ok when the result doesn't fit. Computed
// in 128 bits, then checked. The whole exponent counts: it was clamped to
// u32::MAX, as the interpreter's `checked_pow` was, so `(-1) ** 4294967296`
// came out -1 (security review finding 29). Only 0 and +-1 have powers
// that fit past 127, and squaring them never overflows.
int64_t rain_int_pow(int64_t a, int64_t b, int32_t code, int32_t *ok) {
  __int128 lo, hi;
  int_range(code, &lo, &hi);
  __int128 bb = wide(b, code);
  uint64_t exp = (uint64_t)bb;
  *ok = 1;
  if (exp == 0) return 1;
  __int128 base = wide(a, code), acc = 1;
  while (exp > 1) {
    if ((exp & 1) && __builtin_mul_overflow(acc, base, &acc)) goto overflow;
    exp /= 2;
    if (__builtin_mul_overflow(base, base, &base)) goto overflow;
  }
  if (__builtin_mul_overflow(acc, base, &acc) || acc < lo || acc > hi) goto overflow;
  return (int64_t)acc;
overflow:
  *ok = 0;
  return 0;
}

// `a << b` (left) or `a >> b` for integers of the type `code`, as the
// interpreter defines them: a negative amount shifts the other way, and
// shifting by the width or more gives 0 (or -1 for a negative value
// shifted right).
int64_t rain_int_shift(int64_t a, int64_t b, int32_t code, int32_t left) {
  unsigned __int128 width = (unsigned __int128)(code & 255);
  __int128 va = wide(a, code), vb = wide(b, code);
  unsigned __int128 amount = vb < 0 ? (unsigned __int128)(-vb) : (unsigned __int128)vb;
  int go_left = (vb < 0) ? !left : left;
  if (amount >= width) {
    if (go_left) return 0;
    return va < 0 ? -1 : 0;
  }
  // Shifted as unsigned: a negative value shifted left is undefined in C.
  if (go_left) return (int64_t)wrap_to((__int128)((unsigned __int128)va << (int)amount), code);
  return (int64_t)(va >> (int)amount);
}

// ----- rain dev: descriptors closed since a snapshot -----

// After a rollback (`rain dev --api`, docs/dev.md), a socket or file the
// snapshot had open that has been closed since stays closed: every
// operation on its number fails as on a closed descriptor, and /dev/null
// holds the number until the program closes it, so nothing new gets it
// meanwhile (as the interpreter's `dead` sockets).
#define DEV_MAX_FDS 1024
static unsigned char dev_dead[DEV_MAX_FDS];

static int dev_dead_fd(int64_t fd) { return fd >= 0 && fd < DEV_MAX_FDS && dev_dead[fd]; }

// The number for a call to the system: -1, which it refuses, for one that's
// dead or has more than 32 bits, which would name another descriptor.
static int os_fd(int64_t fd) { return fd < 0 || fd > INT32_MAX || dev_dead_fd(fd) ? -1 : (int)fd; }

// Closing a dead number frees it; true if it was one.
static int dev_close_dead(int64_t fd) {
  if (!dev_dead_fd(fd)) return 0;
  dev_dead[fd] = 0;
  close((int)fd);
  return 1;
}

// ----- output -----

// Shared by every thread, behind a lock.
static char out_buf[1 << 16];
static size_t out_len = 0;
static pthread_mutex_t out_lock = PTHREAD_MUTEX_INITIALIZER;
// Under `rain dev` each line shows as it's written.
static int out_lines;

static void write_all(int fd, const char *s, size_t n) {
  while (n > 0) {
#if RAIN_WINDOWS
    ssize_t w = win_write(fd, s, n);
#else
    ssize_t w = write(fd, s, n);
#endif
    if (w <= 0) return;
    s += w;
    n -= (size_t)w;
  }
}

static void out_flush_locked(void) {
  write_all(1, out_buf, out_len);
  out_len = 0;
}

static void out_flush(void) {
  pthread_mutex_lock(&out_lock);
  out_flush_locked();
  pthread_mutex_unlock(&out_lock);
}

static void out_add(const char *s, size_t n) {
  if (n > sizeof out_buf - out_len) {
    out_flush_locked();
    if (n > sizeof out_buf) {
      write_all(1, s, n);
      return;
    }
  }
  memcpy(out_buf + out_len, s, n);
  out_len += n;
}

void rain_puts(const RainStr *s) {
  pthread_mutex_lock(&out_lock);
  out_add(s->ptr, (size_t)s->len);
  /* No second line ending after one the text has. */
  if (s->len == 0 || s->ptr[s->len - 1] != '\n') out_add("\n", 1);
  if (out_lines) out_flush_locked();
  pthread_mutex_unlock(&out_lock);
}

// ----- the call stack -----

// A place in the source where a panic can happen or a call is made,
// generated by the compiler for each such statement.
typedef struct RainSite {
  const char *fn;       // the function it's in, as panic reports name it
  const char *file;     // file path as shown in reports
  int64_t start, end;   // byte offsets of the span
  const char *loc;      // "file:line:col"
  const char *pad;      // spaces as wide as the line number
  const char *snippet;  // the rendered source lines, from "-->" on
  // For a drop: the label at the span and a second location (where the
  // value was created), or NULL. The snippet already shows them; these are
  // for the machine-readable report.
  const char *label;
  const char *sec_file;
  int64_t sec_start, sec_end;
  const char *sec_label;
  // In a program `rain dev` runs: its function's symbol. Then `start`,
  // `end` (and the second location, when in the same file) are relative
  // to the function's start, `loc`, `pad` and `snippet` are empty, and a
  // panic's report goes to `rain dev`, which renders it from the source as
  // it is (so a function an edit above it moved keeps its code). NULL
  // otherwise.
  const char *key;
} RainSite;

// The site each active frame of the running fiber is at; frame 0 is the
// fiber's first function (`main` for the main fiber). Each fiber has its
// own; generated code reads the running one's from `rain_stack_base`.
// Twice the depth: in dev builds with `rain dev --api`, each frame's table
// of its locals goes in the second half (`dev_frames`, docs/dev.md).
static const RainSite *main_stack[2 * RAIN_STACK_FRAMES];
_Thread_local const RainSite **rain_stack_base = main_stack;
_Thread_local int64_t rain_depth = 0;

// A panic path in generated code publishes its frame's depth through this
// call rather than storing `depth + 1` itself, so the function needn't keep
// `depth + 1` in a register across its calls for its cold paths.

// While a constant's initializer or a `finalize` runs, a panic is reported
// at the statement that started it (the outermost one), like the
// interpreter does. -1 when none is running.
_Thread_local int64_t rain_barrier = -1;

// ----- panics -----

typedef struct Panic {
  const char *code;
  Buf message;
  Buf values;  // "name = value, ..." or empty
  // Ends the program even where panics unwind: a deadlock, or a fiber
  // that blocked holding a `Lock` (the scheduler is mid-switch there).
  int fatal;
} Panic;

#if RAIN_UNWIND
#include <unwind.h>

// A panic on its way out of a fiber: the exception the system's unwinder
// carries (`_Unwind_RaiseException`) past each frame, whose landing pad
// drops what it owns, to the fiber's entry or a `call_catching`.
typedef struct RainPanicEx {
  struct _Unwind_Exception ue;
  // What's printed if it ends the program or a detached fiber, as
  // `panic_exit` would have printed it; `relative`: a raw report for
  // `rain dev` to render.
  Buf report;
  int relative;
  // A `Panic` value's fields: code, message, and the report as people read
  // it (positions only `rain dev` can render are left out).
  Buf code, message, text;
} RainPanicEx;

// A `call_catching` (SPEC §7): what the call began with, put back when a
// panic is caught. Lives in the calling frame (`[8 x i64]` in the IR).
typedef struct RainCatch {
  struct RainCatch *prev;
  struct RainScope *opened;
  int64_t barrier;
  int arenas, level, locks, pad;
} RainCatch;
_Static_assert(sizeof(RainCatch) <= 64, "RainCatch fits the IR's [8 x i64]");
#endif

static void add_frame_note(Buf *b, const char *pad, const RainSite *s) {
  buf_cstr(b, pad);
  buf_cstr(b, " = note: in `");
  buf_cstr(b, s->fn);
  buf_cstr(b, "`");
  // A relative site (`rain dev`) has no rendered location.
  if (s->loc[0]) {
    buf_cstr(b, " at ");
    buf_cstr(b, s->loc);
  }
  buf_cstr(b, "\n");
}

// Length-prefixed field for the machine-readable report.
static void add_field(Buf *b, const char *s, size_t n) {
  char t[24];
  int k = snprintf(t, sizeof t, "%zu:", n);
  buf_add(b, t, (size_t)k);
  buf_add(b, s, n);
}

static void add_field_str(Buf *b, const char *s) { add_field(b, s, strlen(s)); }

// While `rain dev` runs an eval snippet on its command thread, a panic
// there comes back to it (with the raw report) instead of ending the
// program. Not on WASM, which has no `rain dev`.
#if RAIN_ONE_THREAD
#define dev_eval_escape 0
#else
static _Thread_local sigjmp_buf *dev_eval_escape;
static _Thread_local Buf dev_eval_report;
#endif

#if !RAIN_ONE_THREAD && !defined(RAIN_LIBRARY)
static int dev_send_panic(const char *raw, size_t n);
#endif

// The report of a panic whose innermost `n` frames are on the running
// fiber's call stack: `raw` is the machine-readable line (for
// `RAIN_PANIC_RAW`, an eval, and positions only `rain dev` can render),
// else the report as stderr shows it.
static void panic_text(const Panic *p, int raw, int64_t n, Buf *b) {
  const RainSite *top = rain_stack_base[n - 1];
  if (raw) {
    // For `rain run --release --format=json`: the driver renders it.
    buf_cstr(b, "\x1erain-panic ");
    add_field_str(b, p->code);
    add_field(b, p->message.ptr, p->message.len);
    add_field(b, p->values.ptr, p->values.len);
    add_field_str(b, top->label ? top->label : "");
    add_field_str(b, top->sec_file ? top->sec_file : "");
    char t[48];
    int k0 = snprintf(t, sizeof t, "%lld %lld ", (long long)top->sec_start, (long long)top->sec_end);
    buf_add(b, t, (size_t)k0);
    add_field_str(b, top->sec_label ? top->sec_label : "");
    int k = snprintf(t, sizeof t, "%lld ", (long long)n);
    buf_add(b, t, (size_t)k);
    for (int64_t i = n - 1; i >= 0; i--) {
      const RainSite *s = rain_stack_base[i];
      add_field_str(b, s->fn);
      add_field_str(b, s->file);
      k = snprintf(t, sizeof t, "%lld %lld ", (long long)s->start, (long long)s->end);
      buf_add(b, t, (size_t)k);
      add_field_str(b, s->key ? s->key : "");
    }
    buf_cstr(b, "\n");
    return;
  }
  buf_cstr(b, "panic[");
  buf_cstr(b, p->code);
  buf_cstr(b, "]: ");
  buf_add(b, p->message.ptr, p->message.len);
  buf_cstr(b, "\n");
  buf_cstr(b, top->snippet);
  if (p->values.len) {
    buf_cstr(b, top->pad);
    buf_cstr(b, " = note: values: ");
    buf_add(b, p->values.ptr, p->values.len);
    buf_cstr(b, "\n");
  }
  // Long stacks keep the innermost 8 frames and the outermost 2.
  for (int64_t i = 0; i < n; i++) {
    if (n > 12 && i >= 8 && i < n - 2) {
      if (i == 8) {
        char t[64];
        int k = snprintf(t, sizeof t, " = note: ... %lld more frames ...\n", (long long)(n - 10));
        buf_cstr(b, top->pad);
        buf_add(b, t, (size_t)k);
      }
      continue;
    }
    add_frame_note(b, top->pad, rain_stack_base[n - 1 - i]);
  }
  buf_cstr(b, "\n");
}

#if !RAIN_ONE_THREAD
// Fibers on two threads reporting at once: one report, whole.
static pthread_mutex_t panic_lock = PTHREAD_MUTEX_INITIALIZER;
#endif

// The end of the program at a panic: its report (`relative`: one `rain dev`
// renders) and exit code 101.
__attribute__((noreturn)) static void panic_end(const Buf *b, int relative) {
  out_flush();
#if !RAIN_ONE_THREAD && !defined(RAIN_LIBRARY)
  // `rain dev` renders it, before it sees the program end (the socket's
  // lines are read in order).
  if (relative && dev_send_panic(b->ptr, b->len)) _exit(RAIN_PANIC_EXIT);
#else
  (void)relative;
#endif
#if !RAIN_ONE_THREAD
  pthread_mutex_lock(&panic_lock);
#endif
  write_all(2, b->ptr, b->len);
  _exit(RAIN_PANIC_EXIT);
}

#if RAIN_UNWIND
// Whether a panic on the running fiber unwinds it (below, "unwinding").
static int panic_unwinds(void);
// A panic while one unwinds the running fiber (inside a `finalize` its
// landing pads run) ends the program: the first one's report shows first.
static void panic_show_unwinding(void);
// Unwinds the running fiber with this panic; returns only if nothing
// would take it, and then ends the program.
__attribute__((noreturn)) static void panic_unwind(Panic *p, Buf *report, int relative, int64_t n);
#endif

__attribute__((noreturn)) static void panic_exit(Panic *p) {
  out_flush();
  // The report outlives arena blocks the panic unwinds.
  alloc_level = 0;
  int64_t n = rain_barrier >= 0 ? rain_barrier : rain_depth;
  if (n < 1) n = 1;
  Buf b = {0};
  // Positions relative to their functions (a program `rain dev` runs):
  // only `rain dev` can render them.
  int relative = 0;
  for (int64_t i = 0; i < n; i++)
    if (rain_stack_base[i]->key) relative = 1;
  panic_text(p, env_flag("RAIN_PANIC_RAW") || dev_eval_escape || relative, n, &b);
#if !RAIN_ONE_THREAD
  if (dev_eval_escape) {
    dev_eval_report = b;
    siglongjmp(*dev_eval_escape, 1);
  }
#endif
#if RAIN_UNWIND
  if (!p->fatal && panic_unwinds()) panic_unwind(p, &b, relative, n);
  panic_show_unwinding();
#endif
  panic_end(&b, relative);
}

static void add_named_int(Buf *v, const char *name, int64_t x) {
  if (!name) return;
  if (v->len) buf_cstr(v, ", ");
  buf_cstr(v, name);
  buf_cstr(v, " = ");
  add_int(v, x);
}

static void add_named_float(Buf *v, const char *name, double x) {
  if (!name) return;
  if (v->len) buf_cstr(v, ", ");
  buf_cstr(v, name);
  buf_cstr(v, " = ");
  add_float(v, x);
}

static void add_named_str(Buf *v, const char *name, const RainStr *s) {
  if (!name) return;
  if (v->len) buf_cstr(v, ", ");
  buf_cstr(v, name);
  buf_cstr(v, " = ");
  add_debug_str(v, s->ptr, (size_t)s->len);
}

// The name of the integer type `code` names: its width, plus 256 if
// unsigned. (Float conversions pass a plain 32 or 64.)
static const char *int_type(int32_t code) {
  switch (code) {
    case 8: return "Int8";
    case 16: return "Int16";
    case 32: return "Int32";
    case 8 + 256: return "UInt8";
    case 16 + 256: return "UInt16";
    case 32 + 256: return "UInt32";
    case 64 + 256: return "UInt64";
    default: return "Int64";
  }
}

static void add_named_tint(Buf *v, const char *name, int64_t x, int32_t code) {
  if (!name) return;
  if (v->len) buf_cstr(v, ", ");
  buf_cstr(v, name);
  buf_cstr(v, " = ");
  add_tint(v, x, code);
}

// An integer operation failed. kind 0: overflow; 1: division by zero;
// 2: negative power. `na`/`nb` name the operands (NULL if unnamed).
__attribute__((noreturn)) void rain_fail_int(int64_t depth, int32_t kind, int32_t code, const char *op, int64_t a,
                                             int64_t b, const char *na, const char *nb) {
  rain_depth = depth + 1;
  Panic p = {0};
  Buf *m = &p.message;
  if (kind == 0) {
    p.code = "R0101";
    buf_cstr(m, "integer overflow: ");
    add_tint(m, a, code);
    buf_cstr(m, " ");
    buf_cstr(m, op);
    buf_cstr(m, " ");
    add_tint(m, b, code);
    buf_cstr(m, " doesn't fit in ");
    buf_cstr(m, int_type(code));
  } else if (kind == 1) {
    p.code = "R0103";
    add_tint(m, a, code);
    buf_cstr(m, " ");
    buf_cstr(m, op);
    buf_cstr(m, " 0: integer division by zero");
  } else {
    p.code = "R0104";
    add_tint(m, a, code);
    buf_cstr(m, " ** ");
    add_tint(m, b, code);
    buf_cstr(m, ": an integer can't be raised to a negative power");
  }
  add_named_tint(&p.values, na, a, code);
  add_named_tint(&p.values, nb, b, code);
  panic_exit(&p);
}

__attribute__((noreturn)) void rain_fail_neg(int64_t depth, int32_t code, int64_t a, const char *na) {
  rain_depth = depth + 1;
  Panic p = {.code = "R0101"};
  buf_cstr(&p.message, "integer overflow: -(");
  add_tint(&p.message, a, code);
  buf_cstr(&p.message, ") doesn't fit in ");
  buf_cstr(&p.message, int_type(code));
  add_named_tint(&p.values, na, a, code);
  panic_exit(&p);
}

// A conversion like `to_u8` got a value that doesn't fit.
__attribute__((noreturn)) void rain_fail_convert(int64_t depth, int64_t a, int32_t code, const char *target,
                                                 const char *na) {
  rain_depth = depth + 1;
  Panic p = {.code = "R0104"};
  add_tint(&p.message, a, code);
  buf_cstr(&p.message, " doesn't fit in ");
  buf_cstr(&p.message, target);
  add_named_tint(&p.values, na, a, code);
  panic_exit(&p);
}

__attribute__((noreturn)) void rain_fail_float32_cmp(int64_t depth, float a, float b) {
  rain_depth = depth + 1;
  Panic p = {.code = "R0104"};
  buf_cstr(&p.message, "can't order NaN with <=>");
  add_float32(&p.values, a);
  buf_cstr(&p.values, " <=> ");
  add_float32(&p.values, b);
  panic_exit(&p);
}

__attribute__((noreturn)) void rain_fail_float_to_int(int64_t depth, double a, int32_t bits, const char *na) {
  rain_depth = depth + 1;
  Panic p = {.code = "R0104"};
  add_float(&p.message, a);
  buf_cstr(&p.message, " doesn't fit in ");
  buf_cstr(&p.message, int_type(bits));
  add_named_float(&p.values, na, a);
  panic_exit(&p);
}

__attribute__((noreturn)) void rain_fail_float_cmp(int64_t depth, double a, double b) {
  rain_depth = depth + 1;
  Panic p = {.code = "R0104"};
  buf_cstr(&p.message, "can't order NaN with <=>");
  add_float(&p.values, a);
  buf_cstr(&p.values, " <=> ");
  add_float(&p.values, b);
  panic_exit(&p);
}

__attribute__((noreturn)) void rain_fail_str_repeat(int64_t depth, const RainStr *s, int64_t n, const char *ns,
                                                    const char *nn) {
  rain_depth = depth + 1;
  Panic p = {.code = "R0104"};
  buf_cstr(&p.message, "can't repeat a string ");
  add_int(&p.message, n);
  buf_cstr(&p.message, " times");
  add_named_str(&p.values, ns, s);
  add_named_int(&p.values, nn, n);
  panic_exit(&p);
}

__attribute__((noreturn)) void rain_fail_index(int64_t depth, int64_t index, int64_t len) {
  rain_depth = depth + 1;
  Panic p = {.code = "R0107"};
  buf_cstr(&p.message, "index ");
  add_int(&p.message, index);
  buf_cstr(&p.message, " is out of range for an array of size ");
  add_int(&p.message, len);
  panic_exit(&p);
}

// `s[start, count]`: characters from `start`; a count past the end stops at
// the end. A start outside the string or a negative count panics (R0107).
void rain_str_slice(RainStr *out, const RainStr *s, int64_t start, int64_t count, const char *ns,
                    const char *n1, const char *n2) {
  int64_t size = rain_str_size(s);
  if (start < 0 || start > size || count < 0) {
    Panic p = {.code = "R0107"};
    if (count < 0 && start >= 0 && start <= size) {
      buf_cstr(&p.message, "can't take ");
      add_int(&p.message, count);
      buf_cstr(&p.message, " characters of a string");
    } else {
      buf_cstr(&p.message, "index ");
      add_int(&p.message, start);
      buf_cstr(&p.message, " is out of range for a string of size ");
      add_int(&p.message, size);
    }
    add_named_str(&p.values, ns, s);
    add_named_int(&p.values, n1, start);
    add_named_int(&p.values, n2, count);
    panic_exit(&p);
  }
  int64_t from = char_offset(s, start);
  RainStr tail = {s->ptr + from, s->len - from, 0};
  int64_t to = char_offset(&tail, count);
  str_from(out, s->ptr + from, (size_t)to);
}

__attribute__((noreturn)) void rain_fail_key(int64_t depth) {
  rain_depth = depth + 1;
  Panic p = {.code = "R0108"};
  buf_cstr(&p.message, "key not found");
  panic_exit(&p);
}

// A `Shared` value's borrow conflicts with an active one (R0109): the
// running fiber's own (`mine`), or one a fiber paused inside its borrow
// holds across a blocking call. The interpreter has the same messages
// (interpreter-final:crates/interp/src/lib.rs, `borrow_conflict`).
__attribute__((noreturn)) static void fail_borrow(int writable, int mine) {
  Panic p = {.code = "R0109"};
  buf_cstr(&p.message,
           mine ? (writable ? "can't `borrow_mut`: the value is already borrowed"
                            : "can't `borrow`: the value is borrowed for changing")
                : (writable ? "can't `borrow_mut`: another fiber holds a borrow of the value across a blocking call"
                            : "can't `borrow`: another fiber is changing the value across a blocking call"));
  panic_exit(&p);
}

__attribute__((noreturn)) void rain_fail_borrow(int32_t writable) { fail_borrow(writable, 1); }

__attribute__((noreturn)) void rain_fail_assert(int64_t depth) {
  rain_depth = depth + 1;
  Panic p = {.code = "R0106"};
  buf_cstr(&p.message, "assertion failed");
  panic_exit(&p);
}

__attribute__((noreturn)) void rain_fail_assert_eq(int64_t depth, const RainStr *actual, const RainStr *expected,
                                                   int32_t quote) {
  rain_depth = depth + 1;
  Panic p = {.code = "R0106"};
  buf_cstr(&p.message, "assert_eq failed: expected ");
  if (quote)
    add_debug_str(&p.message, expected->ptr, (size_t)expected->len);
  else
    buf_add(&p.message, expected->ptr, (size_t)expected->len);
  buf_cstr(&p.message, ", got ");
  if (quote)
    add_debug_str(&p.message, actual->ptr, (size_t)actual->len);
  else
    buf_add(&p.message, actual->ptr, (size_t)actual->len);
  panic_exit(&p);
}

// A doc example's `# => value`, compared through the value's `inspect`
// (the checker calls this when the type has one).
void rain_doc_expect_text(const RainStr *actual, const RainStr *expected) {
  if (actual->len == expected->len &&
      (actual->len == 0 || memcmp(actual->ptr, expected->ptr, (size_t)actual->len) == 0))
    return;
  Panic p = {.code = "R0106"};
  buf_cstr(&p.message, "doc example: expected `");
  buf_add(&p.message, expected->ptr, (size_t)expected->len);
  buf_cstr(&p.message, "`, got `");
  buf_add(&p.message, actual->ptr, (size_t)actual->len);
  buf_cstr(&p.message, "`");
  panic_exit(&p);
}

// A doc example's `# => value` for a type without `inspect` (the
// interpreter rendered such values itself until it was removed).
__attribute__((noreturn)) void rain_doc_expect_value(const RainStr *expected) {
  Panic p = {.code = "R0106"};
  buf_cstr(&p.message, "doc example: `# => ");
  buf_add(&p.message, expected->ptr, (size_t)expected->len);
  buf_cstr(&p.message, "` compares the value's `inspect`, and its type has none (add `@[Derive(Debug)]`)");
  panic_exit(&p);
}

// `panic(message)`.
__attribute__((noreturn)) void rain_fail_panic(int64_t depth, const RainStr *message) {
  rain_depth = depth + 1;
  Panic p = {.code = "R0112"};
  buf_add(&p.message, message->ptr, (size_t)message->len);
  panic_exit(&p);
}

// A contract clause was false (SPEC §3, "Contracts"): the message names the
// clause, its own message and who broke it.
__attribute__((noreturn)) void rain_fail_contract(int64_t depth, const RainStr *message) {
  rain_depth = depth + 1;
  Panic p = {.code = "R0115"};
  buf_add(&p.message, message->ptr, (size_t)message->len);
  panic_exit(&p);
}

// Calls nested too deep. `nested` is set for the check made when starting
// a constant's initializer or a `finalize`, which words it shorter (as the
// interpreter does).
__attribute__((noreturn)) void rain_fail_depth(int64_t depth, int32_t nested) {
  rain_depth = depth + 1;
  Panic p = {.code = "R0105"};
  buf_cstr(&p.message, "calls nested more than 10000 deep");
  if (!nested) buf_cstr(&p.message, ", usually recursion that never reaches its base case");
  panic_exit(&p);
}

// A `Shared` block's flag (its third word): bit 62 says a fiber panicked
// while lent the value for changing (SPEC §9, poisoning). `s.poisoned?` and
// `s.clear_poison` read and clear it.
#define BORROW_POISON ((uint64_t)1 << 62)
int32_t rain_shared_poisoned(char *h) {
  return (__atomic_load_n((uint64_t *)(h + 16), __ATOMIC_SEQ_CST) & BORROW_POISON) != 0;
}
void rain_shared_clear_poison(char *h) { __atomic_and_fetch((uint64_t *)(h + 16), ~BORROW_POISON, __ATOMIC_SEQ_CST); }

#if RAIN_ONE_THREAD
// ----- one thread, no fibers (WASM, and Windows for now) -----
//
// The checker rejects spawning, scopes, channels, `par_map` and sockets
// for this target, so these only keep the program's symbols resolved; the
// main fiber is the only one, and it sleeps by blocking.

typedef struct RainScope RainScope;
typedef struct RainFiber RainFiber;

#if RAIN_WASM
#define PLATFORM "WASM"
#else
#define PLATFORM "Windows yet"
#endif

__attribute__((noreturn)) static void platform_unsupported(const char *what) {
  Panic p = {.code = "R0112"};
  buf_cstr(&p.message, what);
  buf_cstr(&p.message, " isn't available on " PLATFORM);
  panic_exit(&p);
}

static void sched_init(void) {}
static void sched_end(void) {}
static void sleep_ns(int64_t ns) {
#if RAIN_WINDOWS
  // Never shorter than asked, in steps a DWORD holds.
  for (int64_t ms = (ns + 999999) / 1000000; ms > 0; ms -= 1000000000)
    Sleep(ms < 1000000000 ? (DWORD)ms : 1000000000);
#else
  struct timespec t = {ns / 1000000000, ns % 1000000000};
  nanosleep(&t, 0);
#endif
}

static void *heap_alloc(size_t size) {
  void *p = rain_allocator.alloc(rain_allocator.ctx, size);
  if (!p) out_of_memory();
  LIVE_ADD(1);
  alloc_state.total++;
  memset(p, 0, size);
  return p;
}

static void heap_free(void *p, size_t size) {
  LIVE_ADD(-1);
  rain_allocator.free(rain_allocator.ctx, p, size);
}

void *rain_spawn_args(int64_t size) { return heap_alloc(size ? (size_t)size : 1); }
void rain_spawn_args_free(void *p, int64_t size) { heap_free(p, size ? (size_t)size : 1); }
void *rain_lock_new(void) { return heap_alloc(1); }
void rain_lock_acquire(void *l) { (void)l; }
void rain_lock_release(void *l) { (void)l; }
void rain_lock_free(void *l) { heap_free(l, 1); }
int32_t rain_lock_poisoned(void *l) {
  (void)l;
  return 0;
}
void rain_lock_clear_poison(void *l) { (void)l; }
RainScope *rain_scope_enter(int64_t has_timeout, int64_t ns, int64_t parallel) {
  (void)has_timeout;
  (void)ns;
  (void)parallel;
  platform_unsupported("`scope`");
}
void rain_scope_cancel(RainScope *s) { (void)s; }
int64_t rain_scope_leave(RainScope *s, RainFiber **failed, int64_t *site) {
  (void)s;
  (void)failed;
  (void)site;
  return 0;
}
RainFiber *rain_spawn(RainScope *s, void (*entry)(void *, void *), void *args, int64_t result_size,
                      void (*drop)(void *), int64_t site) {
  (void)s;
  (void)entry;
  (void)args;
  (void)result_size;
  (void)drop;
  (void)site;
  platform_unsupported("spawning a fiber");
}
void rain_detach(void (*entry)(void *, void *), void *args, int64_t result_size,
                 void (*drop)(void *)) {
  (void)entry;
  (void)args;
  (void)result_size;
  (void)drop;
  platform_unsupported("`spawn_detached`");
}
void rain_par_map(int64_t n, void (*task)(void *, int64_t), void *env, char *out, int64_t elem,
                  void (*drop)(void *)) {
  (void)out;
  (void)elem;
  (void)drop;
  for (int64_t i = 0; i < n; i++) task(env, i);
}
void rain_fiber_fail(void) { platform_unsupported("fibers"); }
void rain_fiber_wait(RainFiber *f, void *out) {
  (void)f;
  (void)out;
  platform_unsupported("waiting for a fiber");
}
int32_t rain_fiber_join(RainFiber *f) {
  (void)f;
  platform_unsupported("joining a fiber");
}
void rain_fiber_release(RainFiber *f) { (void)f; }
int32_t rain_sched_sleep(int64_t ns) {
  if (ns <= 0) return 0;
#if RAIN_TEST_WORLD
  test_world_sleep(ns);
#endif
  sleep_ns(ns);
  return 0;
}
int32_t rain_sched_park(void) { platform_unsupported("waiting on a channel"); }
void rain_sched_unpark(int64_t id) { (void)id; }
int64_t rain_sched_current(void) { return 0; }
// One fiber, so every conflict is its own (R0109).
void *rain_borrow(char *h, int32_t writable, int64_t depth) {
  int64_t *flag = (int64_t *)(h + 16);
  rain_depth = depth;
  if (writable) {
    if (*flag != 0) rain_fail_borrow(1);
    *flag = -1;
    return (void *)((uintptr_t)h | 1);
  }
  if (*flag < 0) rain_fail_borrow(0);
  ++*flag;
  return h;
}
void rain_unborrow(void *g) {
  uintptr_t i = (uintptr_t)g;
  int64_t *flag = (int64_t *)((char *)(i & ~(uintptr_t)1) + 16);
  if (i & 1) *flag = 0;
  else --*flag;
}
int32_t rain_sched_cancelled(void) { return 0; }
int64_t rain_net_listen(const RainStr *host, int64_t port) {
  (void)host;
  (void)port;
  platform_unsupported("TCP");
}
int64_t rain_net_listen_reuse_port(const RainStr *host, int64_t port) {
  (void)host;
  (void)port;
  platform_unsupported("TCP");
}
int64_t rain_net_local_port(int64_t fd) {
  (void)fd;
  platform_unsupported("TCP");
}
void rain_net_peer_address(RainArray *out, int64_t fd) {
  (void)out;
  (void)fd;
  platform_unsupported("TCP");
}
int64_t rain_net_peek_state(int64_t fd) {
  (void)fd;
  platform_unsupported("TCP");
}
int64_t rain_net_accept(int64_t fd) {
  (void)fd;
  platform_unsupported("TCP");
}
int64_t rain_net_connect(const RainStr *host, int64_t port) {
  (void)host;
  (void)port;
  platform_unsupported("TCP");
}
int64_t rain_net_connect_ip(const RainArray *address, int64_t port) {
  (void)address;
  (void)port;
  platform_unsupported("TCP");
}
void rain_net_resolve(RainArray *out, const RainStr *host) {
  (void)out;
  (void)host;
  platform_unsupported("TCP");
}
int64_t rain_net_connect_result(int64_t fd) {
  (void)fd;
  platform_unsupported("TCP");
}
void rain_net_read(RainStr *out, int64_t fd, int64_t max) {
  (void)out;
  (void)fd;
  (void)max;
  platform_unsupported("TCP");
}
void rain_net_read_bytes(RainArray *out, int64_t fd, int64_t max) {
  (void)out;
  (void)fd;
  (void)max;
  platform_unsupported("TCP");
}
int64_t rain_net_status(void) { return 0; }
int64_t rain_net_write(int64_t fd, const RainStr *data, int64_t offset) {
  (void)fd;
  (void)data;
  (void)offset;
  platform_unsupported("TCP");
}
int64_t rain_net_write_bytes(int64_t fd, const RainArray *data, int64_t offset) {
  (void)fd;
  (void)data;
  (void)offset;
  platform_unsupported("TCP");
}
void rain_net_close(int64_t fd) { (void)fd; }
void rain_net_error_message(RainStr *out, int64_t code) {
  (void)code;
  static const char msg[] = "TCP isn't available on " PLATFORM;
  str_from(out, msg, sizeof msg - 1);
}
int32_t rain_net_wait(int64_t fd, int32_t write) {
  (void)fd;
  (void)write;
  platform_unsupported("TCP");
}
int32_t rain_net_wait_until(int64_t fd, int32_t write, int64_t deadline) {
  (void)fd;
  (void)write;
  (void)deadline;
  platform_unsupported("TCP");
}
int64_t rain_net_bind_udp(const RainStr *host, int64_t port) {
  (void)host;
  (void)port;
  platform_unsupported("UDP");
}
int64_t rain_net_bind_udp_reuse_port(const RainStr *host, int64_t port) {
  (void)host;
  (void)port;
  platform_unsupported("UDP");
}
int64_t rain_net_receive_from(int64_t fd, RainArray *buffer, void *from) {
  (void)fd;
  (void)buffer;
  (void)from;
  platform_unsupported("UDP");
}
int64_t rain_net_send_to(int64_t fd, const RainArray *data, int64_t count, const void *to) {
  (void)fd;
  (void)data;
  (void)count;
  (void)to;
  platform_unsupported("UDP");
}
int64_t rain_net_duplicate(int64_t fd) {
  (void)fd;
  platform_unsupported("UDP");
}
int64_t rain_net_listen_unix(const RainStr *path, int64_t mode) {
  (void)path;
  (void)mode;
  platform_unsupported("Unix sockets");
}
int64_t rain_net_connect_unix(const RainStr *path) {
  (void)path;
  platform_unsupported("Unix sockets");
}
int64_t rain_net_unix_pair(void) { platform_unsupported("Unix sockets"); }
int64_t rain_net_socket_file_id(const RainStr *path) {
  (void)path;
  platform_unsupported("Unix sockets");
}
int64_t rain_net_remove_socket_file(const RainStr *path, int64_t id) {
  (void)path;
  (void)id;
  platform_unsupported("Unix sockets");
}
#else
// ----- fibers (SPEC §9) -----
//
// Stackful fibers. Each thread runs its own scheduler with the
// interpreter's rules (interpreter-final:crates/interp/src/fiber.rs), so on one thread both
// modes interleave fibers the same way: a spawned fiber goes to the back of
// the ready queue, and so does a woken one; timers are looked at when the
// queue is empty, and also every 61st switch, in (deadline, order added)
// order. Fiber ids count up from 0 (`main`) in spawn order, as in the
// interpreter.
//
// A fiber stays on the thread it starts on (SPEC §9 promises programs
// nothing about that: a later version may move fibers at blocking points).
// A plain scope's fibers start on their spawner's thread and a parallel
// scope's on the thread with the fewest unfinished fibers; detached fibers
// go to worker threads, and a `par_map`'s fibers are spread over all
// threads. Workers start when first needed
// (`RAIN_THREADS` sets how many threads there are in all; the default is
// one per CPU). Threads reach each other through an inbox each, whose
// arrival wakes the thread's poller: to unpark a fiber, to start one there,
// or to say a `par_map` is done.

#define TIMER_EVERY 61
#define STACK_SIZE ((size_t)8 << 20)
#define GUARD_SIZE ((size_t)16 << 10)
#define SHADOW_SIZE (((2 * RAIN_STACK_FRAMES * sizeof(void *)) + 4095) & ~(size_t)4095)
// Where a fiber's stack (growing down) meets its shadow stack (growing up):
// this far past the page boundary at the stack's top, so the stack's first
// 3.5 KB and the shadow stack's first 32 frames share one 4 KB page, and a
// fiber that only waits touches one page rather than two. The
// shadow stack keeps the rest of its mapping, still enough for
// RAIN_STACK_FRAMES.
#define STACK_MEET ((size_t)3584)
_Static_assert(SHADOW_SIZE - STACK_MEET >= 2 * RAIN_STACK_FRAMES * sizeof(void *),
               "the shadow stack must still hold RAIN_STACK_FRAMES frames");
#define STACK_CACHE 16
#define STACK_BATCH 32

enum { F_READY, F_RUNNING, F_PARKED, F_DONE };
enum { P_SLEEP, P_PARK, P_WAIT, P_LEAVE, P_IO, P_GROUP, P_IDLE, P_RESOLVE };
enum { W_NONE, W_UNPARKED, W_TIMER, W_IO, W_CANCELLED };

typedef struct RainScope RainScope;
typedef struct RainFiber RainFiber;
typedef struct Thread Thread;

// A `par_map`'s fibers still running (counted down by every thread), and
// the fiber waiting for them.
typedef struct Group {
  int64_t remaining;
  RainFiber *waiter;
  int64_t waiter_id;
#if RAIN_UNWIND
  // The first element's panic, and a bit per element that panicked (made
  // at the first), under `group_lock`: the others' values are dropped and
  // the waiter panics again.
  int64_t n;
  struct RainPanicEx *panic;
  unsigned char *panicked;
#endif
} Group;

// A message to another thread's scheduler.
// M_READY wakes a fiber waiting for another (`wait`) or for its scope's
// fibers, both of which check again; M_CANCEL wakes the thread's fibers
// parked at a cancellable call inside a scope (by id). M_RESOLVED wakes a
// fiber waiting for a host-name lookup (`dns_lookup`), which checks its
// lookup again, so a stale one does no harm.
enum { M_SPAWN, M_UNPARK, M_GROUP, M_KICK, M_READY, M_CANCEL, M_RESOLVED };
typedef struct Msg {
  int kind;
  int64_t id;        // M_UNPARK, M_GROUP, M_READY, M_RESOLVED: the fiber's id; M_CANCEL: the scope's
  RainFiber *fiber;  // M_SPAWN: the fiber to start there
} Msg;

// A thread: its inbox and its poller (which other threads wake).
struct Thread {
  pthread_mutex_t lock;
  Msg *msgs, *spare;
  size_t nmsgs, cap, spare_cap;
  int64_t pending;  // messages waiting, read without the lock
  int sleeping;     // 1 while it may block in its poller (see send_msg)
  int poller;
  int wake_fd;  // epoll's eventfd
  // epoll: what this thread's poller has registered, by descriptor (see
  // io_arm); grown as needed, only touched by this thread.
  struct IoReg *reg;
  int nreg;
  // Counted in `idle_threads` (read and written by this thread only).
  int idle;
  // Where its list of unfinished fibers starts (a thread-local), for
  // `rain dev` to list them while the program is stopped.
  RainFiber **all;
  // Its place in `threads`.
  int index;
  // Its unfinished fibers (but the main fiber and a worker's own), for
  // placing a parallel scope's fibers; changed atomically.
  int64_t load;
  // Ids for this thread's scopes (with `index`, unique in the program).
  int64_t scope_seq;
  // A spawned fiber has run here (`RAIN_REPORT_THREADS`).
  int ran;
  // A library's thread that called an export, other than the first (which
  // uses `main_thread`): not in `threads`, and it runs its scheduler only
  // while inside an export, so no fiber is placed on it from elsewhere.
  int exported;
};

struct RainFiber {
  void *sp;          // saved stack pointer while it isn't running
  char *mem;         // its stack mapping (guard, stack, shadow stack); 0 for main
  int64_t id;
  Thread *home;      // the thread it runs on
  int permit;        // unparked while it wasn't parked: its next park returns
  // The runtime state that's per fiber, saved while it isn't running.
  const RainSite **shadow;
  int64_t depth, barrier;
  RainArena **arenas;
  int *arena_levels;
  int arenas_top, level;
  RainScope *scope;   // the scope it was spawned into (0 for main)
  RainScope *opened;  // the innermost scope whose block it runs
  int state, park, woke;
  int dev_stopped;    // running, but stopped at a safe point by `rain dev`
  int failed;         // its value is an error
  int reserved;       // ... the first of its scope's, held for the scope
  int has_result;
  uint32_t handles, site;
  RainFiber *next_ready;
  RainFiber *prev, *next;  // unfinished fibers, in the order they were made
  RainFiber *waiters, *waiters_tail, *next_waiter;
  int64_t timer;  // index in the timer heap, or -1
  // The timer is a socket wait's deadline (rain_net_wait_until), kept
  // lazily: it stays in the heap after the wait ends, and a later wait
  // with a later deadline only sets `io_deadline` (0: none), so a busy
  // connection touches the heap about once per timeout rather than once
  // per wait. When it fires it's checked against `io_deadline` (gather).
  int timer_lazy;
  int64_t io_deadline;
  int io_fd, io_write;  // the socket it's parked on
  void (*entry)(void *args, void *out);
  void *args;
  // Or, for one element of a `par_map`: task(task_env, task_i).
  void (*task)(void *env, int64_t i);
  void *task_env;
  int64_t task_i;
  Group *group;
  void (*drop)(void *value);
  int64_t result_size;
  // On another thread than the code holding its handles (a parallel
  // scope's fiber placed elsewhere): its state, handles and result change
  // under `lock`, and the record goes once both sides are done with it,
  // its own thread's side being `released` (its stack gone).
  int remote, released;
  int lock;
  // Set (atomically) when a remote fiber ends: other threads read this,
  // never `state`, which only its own thread touches.
  int done;
  // The `Shared` borrows it holds (their flags), to tell a conflict with
  // a borrow on this thread from one on another.
  int64_t **held;
  int nheld, held_cap;
#if RAIN_UNWIND
  // Its panic, once it has unwound to its entry: for whoever waits for it
  // (`wait`, its scope, its `par_map`) to take and panic with again.
  struct RainPanicEx *panic;
  // A panic is unwinding it (a second one ends the program): that panic.
  int unwinding;
  struct RainPanicEx *in_flight;
  // The `call_catching` calls it's inside, innermost first (`RainCatch`).
  int catches;
  struct RainCatch *catch_top;
  // The `Lock`s it holds, in the order taken: a panic releases and
  // poisons those taken since its innermost `call_catching`.
  struct RainLock **locks;
  int nlocks, locks_cap;
#endif
#if RAIN_ASAN
  void *asan_fake;
  const void *asan_bottom;
  size_t asan_size;
#endif
#if RAIN_TSAN
  void *tsan;
#endif
};

struct RainScope {
  RainScope *parent;       // the innermost scope of the fiber that began it
  RainScope *prev_opened;  // its owner's `opened` before it
  RainFiber *owner;
  Thread *home;  // the owner's thread
  int64_t id;
  int64_t live;  // spawned fibers that haven't finished
  int cancelled, timed_out;
  // `scope(parallel: true)`: fibers spread over the threads, so `live`,
  // `cancelled` and `failed` change atomically. `spread`: a parallel scope
  // was begun inside it, so cancelling it reaches every thread too.
  int parallel, spread;
  RainFiber *failed;
  int64_t timer;
#if RAIN_UNWIND
  // Its first fiber to panic (reserved, like `failed`): the scope's end
  // panics again with it, unless a `wait` took the panic first.
  RainFiber *panicked;
#endif
};

#if RAIN_UNWIND
static void fiber_panicked(RainFiber *f);
static void panic_ex_free(struct RainPanicEx *e);
static struct RainPanicEx *take_panic(RainFiber *f);
__attribute__((noreturn)) static void panic_rethrow(struct RainPanicEx *e);
#if RAIN_ASAN
void __asan_handle_no_return(void);
#endif
#endif

static char *fiber_result(RainFiber *f) {
  return (char *)f + ((sizeof(RainFiber) + 15) & ~(size_t)15);
}

#define MAX_THREADS 64
// Scope ids are a thread's count times this plus the thread's index, which
// is below MAX_THREADS for the program's threads and counts up from there
// for a library's export threads.
#define SCOPE_ID_SPAN ((int64_t)1 << 24)

static Thread main_thread = {.lock = PTHREAD_MUTEX_INITIALIZER, .poller = -1, .wake_fd = -1};
static Thread *threads[MAX_THREADS] = {&main_thread};
static int nthreads = 1;
static int64_t idle_threads;  // threads waiting with nothing that can wake them but a message
static int64_t inflight;      // messages sent and not yet handled

static RainFiber main_fiber = {.shadow = main_stack, .barrier = -1, .timer = -1,
                               .state = F_RUNNING, .home = &main_thread};

// ----- rain dev: stopping the program -----

// Set while `rain dev` stops the program to look at it (`pause`); dev code
// checks it at each function's start and loop's end and waits there
// (`rain_dev_park`). Threads count themselves in `dev_active` while they
// run Rain code, so the stop is complete when none does.
char rain_dev_pause;
static int dev_on;
// The command thread, which runs eval snippets while the program is
// stopped: it never stops itself.
static _Thread_local int dev_is_agent;
static int64_t dev_active;
static pthread_mutex_t dev_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t dev_cond = PTHREAD_COND_INITIALIZER;
// A snapshot is asked for (`snapshot`, under `dev_lock`): the stopped
// thread makes it (`dev_fork`).
static int dev_fork_wanted;
static void (*dev_fork)(void);
// This process is a snapshot's copy that became the program: its first
// thread is gone, so the program's thread ends the process itself.
static int dev_copy;

// This thread is about to wait (or has stopped): it runs no Rain code.
static void dev_quiet(void) {
  if (!dev_on || dev_is_agent) return;
  pthread_mutex_lock(&dev_lock);
  dev_active--;
  pthread_cond_broadcast(&dev_cond);
  pthread_mutex_unlock(&dev_lock);
}

// This thread runs Rain code again, once the program isn't stopped.
static void dev_busy(void) {
  if (!dev_on || dev_is_agent) return;
  pthread_mutex_lock(&dev_lock);
  while (rain_dev_pause) {
    if (dev_fork_wanted && dev_fork) {
      dev_fork_wanted = 0;
      pthread_mutex_unlock(&dev_lock);
      dev_fork();
      pthread_mutex_lock(&dev_lock);
      continue;
    }
    pthread_cond_wait(&dev_cond, &dev_lock);
  }
  dev_active++;
  pthread_mutex_unlock(&dev_lock);
}

// This thread's scheduler.
static _Thread_local Thread *here = &main_thread;
static _Thread_local RainFiber *cur = &main_fiber;
static _Thread_local RainFiber *ready_head, *ready_tail;
static _Thread_local RainFiber *all_head = &main_fiber, *all_tail = &main_fiber;
static _Thread_local RainFiber *last_parked = &main_fiber;
static _Thread_local RainFiber *zombie;  // finished; its stack goes once we've left it
static _Thread_local uint64_t switches;
static _Thread_local int64_t io_waiting;  // fibers parked on sockets
// Fibers parked on host-name lookups, which a helper thread's message
// wakes (`dns_lookup`): the thread isn't stuck while there are any.
static _Thread_local int64_t dns_waiting;
// A worker's own stack, where it waits when nothing's ready (so a fiber
// that just finished can go).
static _Thread_local RainFiber *idle_fiber;

// Called by dev code at a safe point while `rain_dev_pause` is set: the
// running fiber's frames (`depth` of them on `stack`) stay where `rain dev`
// can read them until it goes on.
void rain_dev_park(int64_t depth, const RainSite **stack) {
  if (dev_is_agent) return;
  cur->shadow = stack;
  cur->depth = depth;
  cur->dev_stopped = 1;
  dev_quiet();
  dev_busy();
  cur->dev_stopped = 0;
}
static int64_t next_id = 1;

// Fiber records and scopes don't come from arenas: they outlive blocks.
static void *heap_alloc(size_t size) {
  void *p = rain_allocator.alloc(rain_allocator.ctx, size);
  if (!p) out_of_memory();
  LIVE_ADD(1);
  alloc_state.total++;
  memset(p, 0, size);
  return p;
}

static void heap_free(void *p, size_t size) {
  LIVE_ADD(-1);
  rain_allocator.free(rain_allocator.ctx, p, size);
}

// Arguments for a spawned fiber's function, read when it starts.
void *rain_spawn_args(int64_t size) { return heap_alloc(size ? (size_t)size : 1); }
void rain_spawn_args_free(void *p, int64_t size) { heap_free(p, size ? (size_t)size : 1); }

// --- ids ---

static RainFiber **id_tab;
static size_t id_cap, id_count;
static pthread_mutex_t id_lock = PTHREAD_MUTEX_INITIALIZER;

static size_t id_slot(int64_t id) { return (size_t)((uint64_t)id * 0x9E3779B97F4A7C15ull); }

// The id table's functions run with `id_lock` held.
static void id_put(RainFiber *f) {
  if ((id_count + 1) * 2 > id_cap) {
    size_t old = id_cap;
    RainFiber **t = id_tab;
    id_cap = old ? old * 2 : 64;
    id_tab = calloc(id_cap, sizeof *id_tab);
    if (!id_tab) out_of_memory();
    id_count = 0;
    for (size_t i = 0; i < old; i++)
      if (t[i]) id_put(t[i]);
    free(t);
  }
  size_t i = id_slot(f->id) & (id_cap - 1);
  while (id_tab[i]) i = (i + 1) & (id_cap - 1);
  id_tab[i] = f;
  id_count++;
}

static RainFiber *id_get(int64_t id) {
  if (!id_cap) return 0;
  size_t i = id_slot(id) & (id_cap - 1);
  while (id_tab[i]) {
    if (id_tab[i]->id == id) return id_tab[i];
    i = (i + 1) & (id_cap - 1);
  }
  return 0;
}

static void id_del(int64_t id) {
  size_t m = id_cap - 1, i = id_slot(id) & m;
  while (id_tab[i] && id_tab[i]->id != id) i = (i + 1) & m;
  if (!id_tab[i]) return;
  id_tab[i] = 0;
  id_count--;
  // Shift back the entries after it that probed past it.
  for (size_t j = (i + 1) & m; id_tab[j]; j = (j + 1) & m) {
    size_t home = id_slot(id_tab[j]->id) & m;
    if (((j - home) & m) >= ((j - i) & m)) {
      id_tab[i] = id_tab[j];
      id_tab[j] = 0;
      i = j;
    }
  }
}

// --- time ---

static int64_t now_ns(void) { return mono_ns(); }

// The clock `ns` from now, saturating: a sleep of `Int64::MAX` nanoseconds
// wrapped to a deadline in the past and returned at once (2026-11-02).
static int64_t after_ns(int64_t ns) {
  int64_t at;
  return __builtin_add_overflow(now_ns(), ns, &at) ? INT64_MAX : at;
}

static void sleep_ns(int64_t ns) {
  if (ns <= 0) return;
  struct timespec t = {(time_t)(ns / 1000000000), (long)(ns % 1000000000)};
  while (nanosleep(&t, &t) != 0 && errno == EINTR) {
  }
}

// --- timers: a binary heap by (deadline, order added) ---

typedef struct Timer {
  int64_t at;
  uint64_t seq;
  RainFiber *fiber;  // a sleeping fiber, or
  RainScope *scope;  // a scope's timeout
} Timer;

static _Thread_local Timer *timers;
static _Thread_local int64_t ntimers, timers_cap;
static _Thread_local uint64_t timer_seq;
// How many of the timers are lazy socket deadlines (RainFiber): these wake
// only a fiber waiting on its socket, which `io_waiting` counts already,
// so a deadlock is found as if they weren't there.
static _Thread_local int64_t nlazy;

static int timer_less(const Timer *a, const Timer *b) {
  return a->at < b->at || (a->at == b->at && a->seq < b->seq);
}

static void timer_place(int64_t i) {
  if (timers[i].fiber) timers[i].fiber->timer = i;
  else timers[i].scope->timer = i;
}

static void timer_swap(int64_t i, int64_t j) {
  Timer t = timers[i];
  timers[i] = timers[j];
  timers[j] = t;
  timer_place(i);
  timer_place(j);
}

static void timer_up(int64_t i) {
  while (i > 0 && timer_less(&timers[i], &timers[(i - 1) / 2])) {
    timer_swap(i, (i - 1) / 2);
    i = (i - 1) / 2;
  }
}

static void timer_down(int64_t i) {
  for (;;) {
    int64_t l = 2 * i + 1, r = l + 1, m = i;
    if (l < ntimers && timer_less(&timers[l], &timers[m])) m = l;
    if (r < ntimers && timer_less(&timers[r], &timers[m])) m = r;
    if (m == i) return;
    timer_swap(i, m);
    i = m;
  }
}

static void remove_timer(int64_t i);

static void add_timer(int64_t at, RainFiber *f, RainScope *s) {
  // A fiber has one timer: a lazy socket deadline left from an earlier
  // wait gives way (its wait is over, since the fiber is running).
  if (f && f->timer >= 0) {
    remove_timer(f->timer);
    f->io_deadline = 0;
  }
  if (f) f->timer_lazy = 0;
  if (ntimers == timers_cap) {
    timers_cap = timers_cap ? timers_cap * 2 : 64;
    timers = realloc(timers, (size_t)timers_cap * sizeof *timers);
    if (!timers) out_of_memory();
  }
  timers[ntimers] = (Timer){at, ++timer_seq, f, s};
  timer_place(ntimers);
  timer_up(ntimers++);
}

static void remove_timer(int64_t i) {
  if (timers[i].fiber) {
    timers[i].fiber->timer = -1;
    if (timers[i].fiber->timer_lazy) nlazy--;
    timers[i].fiber->timer_lazy = 0;
  } else {
    timers[i].scope->timer = -1;
  }
  ntimers--;
  if (i == ntimers) return;
  timers[i] = timers[ntimers];
  timer_place(i);
  timer_up(i);
  timer_down(i);
}

// --- stacks ---

static _Thread_local char *stack_cache[STACK_CACHE];
static _Thread_local int stacks_cached;
static _Thread_local char *batch_next;  // the next unused stack of the batch
static _Thread_local int batch_left;    // and how many are left in it

// One stack's share of a batch: a multiple of STACK_ALIGN, so every stack
// begins on a page boundary. mprotect and munmap refuse any other address,
// and then a stack has no guard and is never given back.
#define STACK_ALIGN ((size_t)64 << 10)
static size_t mapping_size(void) {
  return (GUARD_SIZE + STACK_SIZE + SHADOW_SIZE + STACK_ALIGN - 1) & ~(STACK_ALIGN - 1);
}

#if RAIN_ASAN
void __asan_unpoison_memory_region(void const volatile *addr, size_t size);
#endif

static char *new_stack(void) {
  if (stacks_cached) {
    char *m = stack_cache[--stacks_cached];
#if RAIN_ASAN
    // A reused stack still has its last fiber's frames poisoned.
    __asan_unpoison_memory_region(m + GUARD_SIZE, STACK_SIZE + SHADOW_SIZE);
#endif
    return m;
  }
  // No stack to reuse: carve one from this thread's batch, mapping a new
  // batch of STACK_BATCH when it's used up, so spawning many fibers at once
  // costs one mmap per batch rather than one per fiber. Each
  // stack is still its own range with its own guard, so release_stack can
  // unmap it alone (munmap takes part of a mapping).
  if (!batch_left) {
    char *b = mmap(0, mapping_size() * STACK_BATCH, PROT_READ | PROT_WRITE,
                   MAP_PRIVATE | MAP_ANON, -1, 0);
    if (b == MAP_FAILED) out_of_memory();
    batch_next = b;
    batch_left = STACK_BATCH;
  }
  char *m = batch_next;
  batch_next += mapping_size();
  batch_left--;
  mprotect(m, GUARD_SIZE, PROT_NONE);
  return m;
}

static void release_stack(RainFiber *f) {
  if (!f->mem) return;
  if (stacks_cached < STACK_CACHE) stack_cache[stacks_cached++] = f->mem;
  else munmap(f->mem, mapping_size());
  f->mem = 0;
}

// --- the poller: kqueue or epoll ---
//
// kqueue registrations are one-shot and go with the next poll (io_change).
// epoll's are made once per socket, edge-triggered for reading and writing,
// so a wait costs no system call: a thread keeps, per descriptor, the
// generation it registered and the fibers waiting to read and to write.
// Closing a descriptor a fiber can wait on (a socket, rain_net_close; a
// pipe or a pidfd, rain_os_pipe_close; a file, rain_os_fd_close) bumps its
// generation, since the kernel forgets the registration then; a reused
// number is registered again.
// Every wait follows a read, write, accept or connect that would have
// blocked, so an edge after it is never missed (an edge with no fiber
// waiting is dropped: whoever waits next tries the call first).

#if !RAIN_KQUEUE
typedef struct IoReg {
  uint32_t gen;  // the descriptor's generation when it was registered
  int on;
  // Readiness, as tokio keeps it: set by events (and at registration,
  // when nothing is known), cleared when a call finds the socket not ready
  // (EAGAIN, a short read, or the check in io_ready). `closed` (the peer's
  // end, or an error) is cleared only by that check: a short read doesn't
  // see it, the next read does.
  int readable, writable, closed;
  RainFiber *reader, *writer;
} IoReg;

// Per descriptor, in chunks made as they're needed and never freed (any
// thread reads them): its generation, bumped when a socket on it is
// closed, and the thread that last waited on it (its index + 1). A socket
// used from another thread than the one that registered it (a pooled
// connection checked out there) is registered with the new thread's
// poller when it first waits there; the old thread drops its registration
// at its next event for the socket with no fiber of its own waiting, so a
// socket doesn't stay with both pollers. Fibers waiting on one socket from
// two threads at once keep both registrations while they wait.
#define GEN_CHUNK 4096
#define GEN_CHUNKS 1024
typedef struct FdSlot {
  uint32_t gen;
  int32_t user;
} FdSlot;
static FdSlot *fd_slots[GEN_CHUNKS];

static FdSlot *fd_gen_slot(int fd, int make) {
  if (fd < 0 || fd / GEN_CHUNK >= GEN_CHUNKS) return 0;
  FdSlot **c = &fd_slots[fd / GEN_CHUNK];
  FdSlot *chunk = __atomic_load_n(c, __ATOMIC_ACQUIRE);
  if (!chunk && make) {
    FdSlot *fresh = calloc(GEN_CHUNK, sizeof *fresh);
    if (!fresh) out_of_memory();
    if (__atomic_compare_exchange_n(c, &chunk, fresh, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) chunk = fresh;
    else free(fresh);
  }
  return chunk ? &chunk[fd % GEN_CHUNK] : 0;
}

static uint32_t fd_gen(int fd) {
  FdSlot *g = fd_gen_slot(fd, 0);
  return g ? __atomic_load_n(&g->gen, __ATOMIC_ACQUIRE) : 0;
}

// Called before a descriptor a fiber may have waited on is closed.
static void fd_closing(int fd) {
  FdSlot *g = fd_gen_slot(fd, 1);
  if (g) __atomic_add_fetch(&g->gen, 1, __ATOMIC_ACQ_REL);
}

// This thread waits on `fd` now.
static void fd_used_here(int fd) {
  FdSlot *g = fd_gen_slot(fd, 1);
  if (g && __atomic_load_n(&g->user, __ATOMIC_RELAXED) != here->index + 1)
    __atomic_store_n(&g->user, here->index + 1, __ATOMIC_RELAXED);
}

// Whether another thread has waited on `fd` since this one did.
static int fd_used_elsewhere(int fd) {
  FdSlot *g = fd_gen_slot(fd, 0);
  return g && __atomic_load_n(&g->user, __ATOMIC_RELAXED) != here->index + 1;
}

// This thread's record for `fd`, growing the table to hold it.
static IoReg *io_reg(Thread *t, int fd) {
  if (fd >= t->nreg) {
    int n = t->nreg ? t->nreg : 256;
    while (n <= fd) n *= 2;
    IoReg *r = realloc(t->reg, (size_t)n * sizeof *r);
    if (!r) out_of_memory();
    memset(r + t->nreg, 0, (size_t)(n - t->nreg) * sizeof *r);
    t->reg = r;
    t->nreg = n;
  }
  return &t->reg[fd];
}

// The tag of the eventfd's events (descriptors' carry their generation).
#define WAKE_TAG UINT64_MAX
#endif

// A thread's poller, with an event other threads trigger to wake it.
static void poller_init(Thread *t) {
#if RAIN_KQUEUE
  t->poller = kqueue();
  if (t->poller < 0) out_of_memory();
  struct kevent ev;
  EV_SET(&ev, 1, EVFILT_USER, EV_ADD | EV_CLEAR, 0, 0, 0);
  kevent(t->poller, &ev, 1, 0, 0, 0);
#else
  t->poller = epoll_create1(EPOLL_CLOEXEC);
  t->wake_fd = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
  if (t->poller < 0 || t->wake_fd < 0) out_of_memory();
  struct epoll_event ev = {.events = EPOLLIN};
  ev.data.u64 = WAKE_TAG;
  epoll_ctl(t->poller, EPOLL_CTL_ADD, t->wake_fd, &ev);
  // A new poller (a `rain dev` rollback makes one) has nothing registered.
  if (t->nreg) memset(t->reg, 0, (size_t)t->nreg * sizeof *t->reg);
#endif
}

// Wakes a thread waiting on its poller.
static void kick(Thread *t) {
#if RAIN_KQUEUE
  struct kevent ev;
  EV_SET(&ev, 1, EVFILT_USER, 0, NOTE_TRIGGER, 0, 0);
  kevent(t->poller, &ev, 1, 0, 0, 0);
#else
  uint64_t one = 1;
  (void)!write(t->wake_fd, &one, sizeof one);
#endif
}

// A message wakes the thread only if it may be blocking in its poller, and
// only the first such message does: gather sets `sleeping` before it looks
// at `pending` and decides to block, and the sender sets `pending` before
// it looks at `sleeping` (both sequentially consistent), so either the
// thread sees the message and doesn't block or the sender sees it sleeping
// and wakes it. A thread that's running drains its inbox at its next
// gather anyway. Waking it for every message cost an eventfd write and
// read per fiber handed to another thread, the biggest single cost of
// spawning many fibers on Linux.
static void send_msg(Thread *t, Msg m) {
  __atomic_fetch_add(&inflight, 1, __ATOMIC_SEQ_CST);
  pthread_mutex_lock(&t->lock);
  if (t->nmsgs == t->cap) {
    t->cap = t->cap ? t->cap * 2 : 16;
    t->msgs = realloc(t->msgs, t->cap * sizeof *t->msgs);
    if (!t->msgs) out_of_memory();
  }
  t->msgs[t->nmsgs++] = m;
  __atomic_fetch_add(&t->pending, 1, __ATOMIC_SEQ_CST);
  pthread_mutex_unlock(&t->lock);
  if (__atomic_exchange_n(&t->sleeping, 0, __ATOMIC_SEQ_CST)) kick(t);
}

#if RAIN_KQUEUE
// Registrations not yet given to the kernel. `kevent` takes changes and
// returns events in one call, so a fiber that waits on a socket costs no
// system call of its own: its registration goes with the scheduler's next
// poll (gather), which happens before the fiber can be woken. A change for
// a descriptor closed meanwhile comes back as an EV_ERROR event and is
// skipped, as the separate call's error was ignored before.
#define IO_CHANGES 64
static _Thread_local struct kevent io_changes[IO_CHANGES];
static _Thread_local int io_nchanges;

static void io_flush(void) {
  if (io_nchanges == 0) return;
  struct kevent errs[IO_CHANGES];
  int n = io_nchanges;
  io_nchanges = 0;
  // Each change comes back as a receipt (an EV_ERROR entry, with 0 or the
  // error; there's nothing to do with either), and only that: without
  // EV_RECEIPT the call also returned events that were pending, which
  // were dropped here, so a fiber whose one-shot event they were never woke
  // (more than 64 socket waits cancelled at once, 2026-11-02).
  for (int i = 0; i < n; i++) io_changes[i].flags |= EV_RECEIPT;
  (void)kevent(here->poller, io_changes, n, errs, n, &(struct timespec){0, 0});
}

static void io_change(int fd, int filter, int flags, void *udata) {
  if (io_nchanges == IO_CHANGES) io_flush();
  EV_SET(&io_changes[io_nchanges], fd, filter, flags, 0, 0, udata);
  io_nchanges++;
}
#endif

#if !RAIN_KQUEUE
// This thread's registration of `fd`, made the first time (or again once
// the number's been reused).
static IoReg *io_register(int fd) {
  IoReg *r = io_reg(here, fd);
  fd_used_here(fd);
  uint32_t gen = fd_gen(fd);
  if (!r->on || r->gen != gen) {
    struct epoll_event ev = {.events = EPOLLIN | EPOLLOUT | EPOLLRDHUP | EPOLLET};
    ev.data.u64 = (uint64_t)gen << 32 | (uint32_t)fd;
    if (epoll_ctl(here->poller, EPOLL_CTL_ADD, fd, &ev) < 0 && errno == EEXIST)
      epoll_ctl(here->poller, EPOLL_CTL_MOD, fd, &ev);
    r->on = 1;
    r->gen = gen;
    r->readable = r->writable = 1;
    r->closed = 0;
    r->reader = r->writer = 0;
  }
  return r;
}

// Whether a wait on `fd` can return at once: the socket may be ready (an
// event said so, or nothing has said it isn't), and a check without
// waiting (poll) finds it is. Otherwise the flag is cleared, so the wait
// parks until an edge, which the registration reports from then on. The
// check is skipped when a call just found the socket not ready, as a read
// or write that would have blocked does before most waits.
static int io_ready(int fd, int write) {
  IoReg *r = io_register(fd);
  if (write ? !r->writable : !(r->readable || r->closed)) return 0;
  struct pollfd p = {.fd = fd, .events = write ? POLLOUT : POLLIN};
  if (poll(&p, 1, 0) > 0 && p.revents) return 1;
  if (write) r->writable = 0;
  else r->readable = r->closed = 0;
  return 0;
}
#endif

static void io_arm(RainFiber *f) {
#if RAIN_KQUEUE
  io_change(f->io_fd, f->io_write ? EVFILT_WRITE : EVFILT_READ, EV_ADD | EV_ONESHOT, f);
#else
  IoReg *r = io_register(f->io_fd);
  if (f->io_write) r->writer = f;
  else r->reader = f;
#endif
}

// Whether a read on `fd` known to be drained can be skipped: with kqueue
// always; with epoll if this thread's poller has the socket registered and
// no event has said data came since.
static int io_may_skip_read(int fd) {
#if RAIN_KQUEUE
  (void)fd;
  return 1;
#else
  if (fd >= here->nreg) return 0;
  IoReg *r = &here->reg[fd];
  return r->on && r->gen == fd_gen(fd) && !r->readable && !r->closed;
#endif
}

// A read (or accept) on `fd` found it empty, or took all there was.
static void io_read_drained(int fd) {
#if RAIN_KQUEUE
  (void)fd;
#else
  if (fd < here->nreg) here->reg[fd].readable = 0;
#endif
}

// A write on `fd` found its buffer full.
static void io_write_blocked(int fd) {
#if RAIN_KQUEUE
  (void)fd;
#else
  if (fd < here->nreg) here->reg[fd].writable = 0;
#endif
}

static void io_disarm(RainFiber *f) {
#if RAIN_KQUEUE
  io_change(f->io_fd, f->io_write ? EVFILT_WRITE : EVFILT_READ, EV_DELETE, 0);
#else
  // The registration stays; the fiber just isn't waiting any more.
  if (f->io_fd < here->nreg) {
    IoReg *r = &here->reg[f->io_fd];
    if (r->reader == f) r->reader = 0;
    if (r->writer == f) r->writer = 0;
  }
#endif
}

#define IO_BATCH 64
#define POLL_MAX_NS ((int64_t)INT32_MAX * 1000000)

// Fibers whose sockets are ready, waiting up to `timeout_ns` (-1: until
// one is, 0: not at all), in the order the kernel reported them. Sorting
// them by id (until 2026-12-18) served the same fibers last in every
// batch, so their connections kept missing the next poll and got about
// half the others' turns.
//
// A signal ends the wait early, with none ready: the scheduler works out
// the time left and waits again. Waiting again here started over with all of
// `timeout_ns`, so signals coming more often than that kept every timer
// from firing (2026-12-27).
static int poll_io(int64_t timeout_ns, RainFiber **got) {
  int n, poller = here->poller;
#if RAIN_KQUEUE
  struct kevent evs[IO_BATCH];
  struct timespec ts = {(time_t)(timeout_ns / 1000000000), (long)(timeout_ns % 1000000000)};
  // Queued registrations go with this call. They're applied before it
  // waits, so a wait a signal ends has still made them.
  int nch = io_nchanges;
  io_nchanges = 0;
  n = kevent(poller, io_changes, nch, evs, IO_BATCH, timeout_ns < 0 ? 0 : &ts);
#else
  struct epoll_event evs[IO_BATCH];
  int ms = timeout_ns < 0 ? -1 : (int)((timeout_ns + 999999) / 1000000);
  n = epoll_wait(poller, evs, IO_BATCH, ms);
#endif
  int k = 0;
  for (int i = 0; i < n; i++) {
#if RAIN_KQUEUE
    // A failed change (EV_ERROR) is reported as an event: not a wake.
    if (evs[i].flags & EV_ERROR) continue;
    RainFiber *f = evs[i].filter == EVFILT_USER ? 0 : evs[i].udata;
    // A wake from another thread is handled with the inbox.
    if (f && f->state == F_PARKED && f->park == P_IO) got[k++] = f;
#else
    uint64_t tag = evs[i].data.u64;
    if (tag == WAKE_TAG) {
      // A wake from another thread is handled with the inbox.
      uint64_t v;
      (void)!read(here->wake_fd, &v, sizeof v);
      continue;
    }
    int fd = (int)(uint32_t)tag;
    if (fd >= here->nreg) continue;
    IoReg *r = &here->reg[fd];
    // An event from a registration since replaced.
    if (!r->on || r->gen != (uint32_t)(tag >> 32)) continue;
    uint32_t e = evs[i].events;
    if (e & (EPOLLIN | EPOLLRDHUP | EPOLLHUP | EPOLLERR)) r->readable = 1;
    if (e & (EPOLLRDHUP | EPOLLHUP | EPOLLERR)) r->closed = 1;
    if (e & (EPOLLOUT | EPOLLHUP | EPOLLERR)) r->writable = 1;
    RainFiber *rd = r->reader, *wr = r->writer;
    if (!rd && !wr && fd_used_elsewhere(fd)) {
      // The socket has moved to another thread's poller (see FdSlot).
      epoll_ctl(here->poller, EPOLL_CTL_DEL, fd, 0);
      r->on = 0;
      continue;
    }
    if (rd && (e & (EPOLLIN | EPOLLRDHUP | EPOLLHUP | EPOLLERR))) {
      r->reader = 0;
      if (rd->state == F_PARKED && rd->park == P_IO) got[k++] = rd;
    }
    if (wr && (e & (EPOLLOUT | EPOLLHUP | EPOLLERR))) {
      r->writer = 0;
      if (wr->state == F_PARKED && wr->park == P_IO) got[k++] = wr;
    }
#endif
  }
  return k;
}

// --- switching ---

static void fiber_start(void);

// Saves the callee-saved registers on this stack, stores its pointer in
// `*save`, and restores those of the stack `to` points at.
//
// It's assembly of its own, not a C function with assembly inside, so a C
// compiler can't look into it. GCC ignores `naked` on aarch64, and seeing
// a body that never names `save` or `to` it dropped both: every switch
// went to whatever the registers held.
__attribute__((visibility("hidden"))) void rain_ctx_switch(void **save, void *to);

#define ASM_STR2(x) #x
#define ASM_STR(x) ASM_STR2(x)
// The name as C's symbols have it (`_rain_ctx_switch` on macOS).
#define CTX_SWITCH ASM_STR(__USER_LABEL_PREFIX__) "rain_ctx_switch"
// In a section of its own, so links can drop it (`-ffunction-sections`).
#if defined(__APPLE__)
#define CTX_SWITCH_BEGIN                              \
  ".text\n"                                           \
  ".private_extern " CTX_SWITCH "\n"                  \
  ".globl " CTX_SWITCH "\n"                           \
  ".p2align 4\n" CTX_SWITCH ":\n"
#define CTX_SWITCH_END
#else
#define CTX_SWITCH_BEGIN                                               \
  ".pushsection .text.rain_ctx_switch,\"ax\",%progbits\n"              \
  ".hidden " CTX_SWITCH "\n"                                           \
  ".globl " CTX_SWITCH "\n"                                            \
  ".type " CTX_SWITCH ", %function\n"                                  \
  ".p2align 4\n" CTX_SWITCH ":\n"
#define CTX_SWITCH_END                       \
  ".size " CTX_SWITCH ", .-" CTX_SWITCH "\n" \
  ".popsection\n"
#endif

#if defined(__aarch64__)
__asm__(
    CTX_SWITCH_BEGIN
    "sub sp, sp, #176\n"
    "stp x19, x20, [sp, #0]\n"
    "stp x21, x22, [sp, #16]\n"
    "stp x23, x24, [sp, #32]\n"
    "stp x25, x26, [sp, #48]\n"
    "stp x27, x28, [sp, #64]\n"
    "stp x29, x30, [sp, #80]\n"
    "stp d8, d9, [sp, #96]\n"
    "stp d10, d11, [sp, #112]\n"
    "stp d12, d13, [sp, #128]\n"
    "stp d14, d15, [sp, #144]\n"
    "mov x9, sp\n"
    "str x9, [x0]\n"
    "mov sp, x1\n"
    "ldp x19, x20, [sp, #0]\n"
    "ldp x21, x22, [sp, #16]\n"
    "ldp x23, x24, [sp, #32]\n"
    "ldp x25, x26, [sp, #48]\n"
    "ldp x27, x28, [sp, #64]\n"
    "ldp x29, x30, [sp, #80]\n"
    "ldp d8, d9, [sp, #96]\n"
    "ldp d10, d11, [sp, #112]\n"
    "ldp d12, d13, [sp, #128]\n"
    "ldp d14, d15, [sp, #144]\n"
    "add sp, sp, #176\n"
    "ret\n"
    CTX_SWITCH_END);

// A new fiber's first switch "returns" into `fiber_start`.
static void *ctx_init(char *top) {
  void **sp = (void **)(top - 176);
  memset(sp, 0, 176);
  sp[11] = (void *)fiber_start;  // x30
  return sp;
}
#elif defined(__x86_64__)
__asm__(
    CTX_SWITCH_BEGIN
    "pushq %rbp\n"
    "pushq %rbx\n"
    "pushq %r12\n"
    "pushq %r13\n"
    "pushq %r14\n"
    "pushq %r15\n"
    "subq $8, %rsp\n"
    "stmxcsr (%rsp)\n"
    "fnstcw 4(%rsp)\n"
    "movq %rsp, (%rdi)\n"
    "movq %rsi, %rsp\n"
    "ldmxcsr (%rsp)\n"
    "fldcw 4(%rsp)\n"
    "addq $8, %rsp\n"
    "popq %r15\n"
    "popq %r14\n"
    "popq %r13\n"
    "popq %r12\n"
    "popq %rbx\n"
    "popq %rbp\n"
    "ret\n"
    CTX_SWITCH_END);

static void *ctx_init(char *top) {
  // Control words, six registers, `fiber_start`, and a zero return address
  // for it, so it starts with the stack aligned as after a call.
  uint64_t *sp = (uint64_t *)(top - 72);
  memset(sp, 0, 72);
  sp[0] = 0x1F80 | ((uint64_t)0x037F << 32);
  sp[7] = (uint64_t)(uintptr_t)fiber_start;
  return sp;
}
#else
#error "fibers need a context switch for this architecture"
#endif

#if RAIN_ASAN
void __sanitizer_start_switch_fiber(void **fake_stack_save, const void *bottom, size_t size);
void __sanitizer_finish_switch_fiber(void *fake_stack_save, const void **bottom_old,
                                     size_t *size_old);
static _Thread_local RainFiber *switching_from;

static void asan_arrived(void) {
  const void *bottom;
  size_t size;
  __sanitizer_finish_switch_fiber(cur->asan_fake, &bottom, &size);
  // The main fiber's stack bounds are learned on its first switch away.
  if (switching_from && !switching_from->mem && !switching_from->asan_bottom) {
    switching_from->asan_bottom = bottom;
    switching_from->asan_size = size;
  }
}
#endif

static void save_state(RainFiber *f) {
  f->shadow = rain_stack_base;
  f->depth = rain_depth;
  f->barrier = rain_barrier;
  f->arenas = arena_stack;
  f->arena_levels = arena_saved;
  f->arenas_top = arena_top;
  f->level = alloc_level;
}

static void load_state(RainFiber *f) {
  rain_stack_base = f->shadow;
  rain_depth = f->depth;
  rain_barrier = f->barrier;
  arena_stack = f->arenas;
  arena_saved = f->arena_levels;
  arena_top = f->arenas_top;
  alloc_level = f->level;
}

// A remote fiber's lock (see RainFiber): held for a few loads and stores.
static void fiber_lock(RainFiber *f) {
  while (__atomic_exchange_n(&f->lock, 1, __ATOMIC_ACQUIRE)) {
    while (__atomic_load_n(&f->lock, __ATOMIC_RELAXED)) {
#if defined(__aarch64__)
      __asm__ volatile("yield");
#elif defined(__x86_64__)
      __asm__ volatile("pause");
#endif
    }
  }
}

static void fiber_unlock(RainFiber *f) { __atomic_store_n(&f->lock, 0, __ATOMIC_RELEASE); }

static void free_fiber(RainFiber *f) {
  pthread_mutex_lock(&id_lock);
  id_del(f->id);
  pthread_mutex_unlock(&id_lock);
  free(f->arenas);
  free(f->arena_levels);
  free(f->held);
#if RAIN_UNWIND
  free(f->locks);
  panic_ex_free(f->panic);
#endif
#if RAIN_TSAN
  if (f->tsan) __tsan_destroy_fiber(f->tsan);
#endif
  heap_free(f, ((sizeof(RainFiber) + 15) & ~(size_t)15) + (size_t)f->result_size);
}

// Right after arriving on a fiber: the finished fiber we left goes.
static void arrived(void) {
  RainFiber *z = zombie;
  if (!z || z == cur) return;
  zombie = 0;
  release_stack(z);
  if (z->remote) {
    // Its handles are on another thread, which may be done with it too.
    fiber_lock(z);
    z->released = 1;
    int gone = z->handles == 0 && !z->reserved;
    fiber_unlock(z);
    if (gone) free_fiber(z);
  } else if (z->handles == 0 && !z->reserved) {
    free_fiber(z);
  }
}

static void switch_to(RainFiber *next) {
  RainFiber *prev = cur;
  next->state = F_RUNNING;
  if (next == prev) return;
  save_state(prev);
  cur = next;
  load_state(next);
#if RAIN_TSAN
  // The main fiber and a worker's own run on the thread's own stack.
  if (!prev->tsan) prev->tsan = __tsan_get_current_fiber();
  if (!next->tsan) next->tsan = __tsan_get_current_fiber();
  __tsan_switch_to_fiber(next->tsan, 0);
#endif
#if RAIN_ASAN
  switching_from = prev;
  __sanitizer_start_switch_fiber(prev->state == F_DONE ? 0 : &prev->asan_fake,
                                 next->asan_bottom, next->asan_size);
#endif
  rain_ctx_switch(&prev->sp, next->sp);
#if RAIN_ASAN
  asan_arrived();
#endif
  arrived();
}

static void make_ready(RainFiber *f) {
  f->state = F_READY;
  f->next_ready = 0;
  if (ready_tail) ready_tail->next_ready = f;
  else ready_head = f;
  ready_tail = f;
}

static void wake(RainFiber *f, int why) {
  // A socket wait's deadline stays in the heap (lazily, see RainFiber).
  if (f->park == P_SLEEP && f->timer >= 0) remove_timer(f->timer);
  if (f->park == P_IO) {
    io_disarm(f);
    io_waiting--;
  }
  f->woke = why;
  make_ready(f);
}

static RainScope *current_scope(RainFiber *f) { return f->opened ? f->opened : f->scope; }

static int in_scope(RainFiber *f, RainScope *s) {
  for (RainScope *x = current_scope(f); x; x = x->parent)
    if (x == s) return 1;
  return 0;
}

// A scope may be cancelled from another thread (a parallel one, or one a
// parallel scope was begun in), so the flag is read atomically.
static int cancelled(RainFiber *f) {
  for (RainScope *x = current_scope(f); x; x = x->parent)
    if (__atomic_load_n(&x->cancelled, __ATOMIC_ACQUIRE)) return 1;
  return 0;
}

// Whether the fiber runs inside the scope with this id (its scopes are
// all alive: each waits for what runs inside it).
static int in_scope_id(RainFiber *f, int64_t id) {
  for (RainScope *x = current_scope(f); x; x = x->parent)
    if (x->id == id) return 1;
  return 0;
}

static void send_msg(Thread *t, Msg m);

// Wakes this thread's fibers parked at a cancellable call inside the scope
// with this id, in the order the fibers were made.
static void cancel_here(int64_t id) {
  for (RainFiber *f = all_head; f; f = f->next)
    if (f->state == F_PARKED &&
        (f->park == P_SLEEP || f->park == P_PARK || f->park == P_IO || f->park == P_RESOLVE) &&
        in_scope_id(f, id))
      wake(f, W_CANCELLED);
}

// Cancels the scope: its fibers on this thread wake now, and when its
// fibers (or those of a parallel scope inside it) may be on other threads,
// each other thread is told. The message carries the scope's id, never
// its address: the scope may be gone by the time it's read. A fiber there
// about to park checks `cancelled` first, and one already parked is woken
// by the message, so none is missed.
static void cancel(RainScope *s) {
  if (s->parallel || __atomic_load_n(&s->spread, __ATOMIC_ACQUIRE)) {
    if (__atomic_exchange_n(&s->cancelled, 1, __ATOMIC_ACQ_REL)) return;
    cancel_here(s->id);
    int n = __atomic_load_n(&nthreads, __ATOMIC_SEQ_CST);
    for (int i = 0; i < n; i++)
      if (threads[i] != here) send_msg(threads[i], (Msg){M_CANCEL, s->id, 0});
    return;
  }
  if (s->cancelled) return;
  __atomic_store_n(&s->cancelled, 1, __ATOMIC_RELEASE);
  cancel_here(s->id);
}

// Wakes what's due: sockets that are ready (waiting for one, or for the
// next timer, if `wait`), then due timers in order, then the fibers whose
// sockets are ready, in the order they were made.
static void local_unpark(RainFiber *f);
static void adopt(RainFiber *f);

// Whether a fiber record found by id (holding `id_lock`) can be used by
// this thread after letting go of the lock: one of its own that another
// thread can't free meanwhile. A remote fiber whose stack is released can
// be freed by the thread holding its last handle at any moment (it's
// done, so nothing is left to do with it); `released` is written only by
// the fiber's own thread, this one.
static int mine_to_use(RainFiber *f) { return f->home == here && !f->released; }

// Handles the messages other threads sent this one.
static void drain_inbox(void) {
  if (!__atomic_load_n(&here->pending, __ATOMIC_SEQ_CST)) return;
  pthread_mutex_lock(&here->lock);
  Msg *m = here->msgs;
  size_t n = here->nmsgs, cap = here->cap;
  here->msgs = here->spare;
  here->cap = here->spare_cap;
  here->nmsgs = 0;
  __atomic_fetch_sub(&here->pending, (int64_t)n, __ATOMIC_SEQ_CST);
  pthread_mutex_unlock(&here->lock);
  // Stop counting as idle before marking any message handled: a thread
  // looking for a deadlock reads `inflight` first, then `idle_threads`, so
  // it can never see this thread idle with its message already gone.
  if (n > 0 && here->idle) {
    here->idle = 0;
    __atomic_sub_fetch(&idle_threads, 1, __ATOMIC_SEQ_CST);
  }
  for (size_t i = 0; i < n; i++) {
    RainFiber *f = m[i].fiber;
    if (m[i].kind == M_CANCEL) {
      cancel_here(m[i].id);
      f = 0;
    } else if (m[i].kind != M_SPAWN && m[i].kind != M_KICK) {
      pthread_mutex_lock(&id_lock);
      f = id_get(m[i].id);
      if (f && !mine_to_use(f)) f = 0;
      pthread_mutex_unlock(&id_lock);
    }
    if (f) {
      if (m[i].kind == M_SPAWN) adopt(f);
      else if (m[i].kind == M_UNPARK) local_unpark(f);
      else if (m[i].kind == M_GROUP && f->state == F_PARKED && f->park == P_GROUP)
        make_ready(f);
      else if (m[i].kind == M_READY && f->state == F_PARKED &&
               (f->park == P_WAIT || f->park == P_LEAVE))
        make_ready(f);
      else if (m[i].kind == M_RESOLVED && f->state == F_PARKED && f->park == P_RESOLVE)
        wake(f, W_UNPARKED);
    }
    __atomic_fetch_sub(&inflight, 1, __ATOMIC_SEQ_CST);
  }
  // Keep the array for the next batch.
  here->spare = m;
  here->spare_cap = cap;
}

static void gather(int wait) {
  // -1 waits until something happens; a timer due already (by any amount:
  // one due 1 ns ago was taken for -1) doesn't wait at all.
  int64_t timeout = 0;
  if (wait) timeout = ntimers ? timers[0].at - now_ns() : -1;
  if (wait && ntimers && timeout < 0) timeout = 0;
  // A long wait is cut to about 24 days, which the pollers take (the
  // timers are looked at again when it ends).
  if (timeout > POLL_MAX_NS) timeout = POLL_MAX_NS;
  RainFiber *got[2 * IO_BATCH];
  int k = 0;
  // About to wait: say so before looking at the inbox once more, so a
  // message sent from here on wakes this thread (send_msg).
  if (wait && timeout != 0) {
    __atomic_store_n(&here->sleeping, 1, __ATOMIC_SEQ_CST);
    if (__atomic_load_n(&here->pending, __ATOMIC_SEQ_CST)) timeout = 0;
  }
  // Waiting on the poller, so other threads can wake this one.
#if RAIN_KQUEUE
  // Queued registration changes go to the kernel now even with no fiber
  // waiting, so none is left pointing at a fiber that has moved on.
  if (wait || io_waiting || io_nchanges) k = poll_io(timeout, got);
#else
  if (wait || io_waiting) k = poll_io(timeout, got);
#endif
  __atomic_store_n(&here->sleeping, 0, __ATOMIC_RELAXED);
  // The clock is read only when a timer could be due.
  int64_t now = ntimers ? now_ns() : 0;
  while (ntimers && timers[0].at <= now) {
    Timer t = timers[0];
    int lazy = t.fiber && t.fiber->timer_lazy;
    remove_timer(0);
    if (lazy) {
      // A socket deadline (kept lazily, see RainFiber): the fiber's wait
      // now may have a later one, or none, or it may not be waiting.
      RainFiber *f = t.fiber;
      int waiting = f->state == F_PARKED && f->park == P_IO && f->io_deadline;
      if (waiting && f->io_deadline <= now) {
        io_disarm(f);
        io_waiting--;
        f->io_deadline = 0;
        f->woke = W_TIMER;
        make_ready(f);
      } else if (f->io_deadline > now) {
        add_timer(f->io_deadline, f, 0);
        f->timer_lazy = 1;
        nlazy++;
      } else {
        f->io_deadline = 0;
      }
    } else if (t.fiber) {
      t.fiber->woke = W_TIMER;
      make_ready(t.fiber);
    } else {
      t.scope->timed_out = 1;
      cancel(t.scope);
    }
  }
  for (int i = 0; i < k; i++) {
    if (got[i]->state != F_PARKED || got[i]->park != P_IO) continue;
    io_waiting--;
    got[i]->woke = W_IO;
    make_ready(got[i]);
  }
  drain_inbox();
}

__attribute__((noreturn)) static void fail_deadlock(void) {
  Panic p = {.code = "R0110", .fatal = 1};
  buf_cstr(&p.message, "deadlock: every fiber is waiting, and nothing can wake them");
  panic_exit(&p);
}

__attribute__((noreturn)) static void fail_nested(const char *what) {
  Panic p = {.code = "R0110"};
  buf_cstr(&p.message, "can't ");
  buf_cstr(&p.message, what);
  buf_cstr(&p.message, " inside `finalize` or a constant's initializer");
  panic_exit(&p);
}

// This thread waits in the scheduler, on its current fiber's stack: that
// fiber's frames are kept in its record, so `rain dev` sees them.
static void dev_wait_here(void) {
  if (!dev_on || dev_is_agent) return;
  save_state(cur);
  dev_quiet();
}

// Runs the next ready fiber (the running one is parked or finished).
static void schedule(void) {
  switches++;
  if (switches % TIMER_EVERY == 0) gather(0);
  for (;;) {
    RainFiber *f = ready_head;
    if (f) {
      // `rain dev` is stopping the program: wait here, between fibers.
      if (__atomic_load_n(&rain_dev_pause, __ATOMIC_RELAXED)) {
        dev_wait_here();
        dev_busy();
      }
      ready_head = f->next_ready;
      if (!ready_head) ready_tail = 0;
      switch_to(f);
      return;
    }
    // A finished fiber doesn't wait on its own stack: the worker's does.
    if (cur->state == F_DONE && idle_fiber) {
      switch_to(idle_fiber);
      return;
    }
    // Output written so far shows before the program waits.
    out_flush();
    int threads_now = __atomic_load_n(&nthreads, __ATOMIC_SEQ_CST);
    int stuck = ntimers == nlazy && !io_waiting && !dns_waiting &&
                !__atomic_load_n(&here->pending, __ATOMIC_SEQ_CST);
    // The main thread, or a library's export thread, with no other thread
    // that could wake it.
    if (stuck && threads_now == 1 && (here == &main_thread || here->exported)) {
      // Report where the last fiber to wait is waiting.
      if (cur->state == F_DONE) load_state(last_parked);
      fail_deadlock();
    }
    // An export thread isn't counted among the threads: it waits for a
    // message without taking part in finding a deadlock.
    if (!stuck || here->exported) {
      dev_wait_here();
      gather(1);
      dev_busy();
      continue;
    }
    // Only a message can wake this thread now. Once every thread is so,
    // with no message on its way, nothing can: the main thread reports
    // the deadlock, where its last fiber to wait is waiting.
    // `inflight` is read before counting this thread idle (see
    // `drain_inbox`): zero there means every message sent so far was handled
    // by a thread that stopped counting as idle first.
    int64_t sent = __atomic_load_n(&inflight, __ATOMIC_SEQ_CST);
    here->idle = 1;
    int64_t idle = __atomic_add_fetch(&idle_threads, 1, __ATOMIC_SEQ_CST);
    if (idle == threads_now && sent == 0 && !__atomic_load_n(&inflight, __ATOMIC_SEQ_CST)) {
      if (here == &main_thread) {
        if (cur->state == F_DONE) load_state(last_parked);
        fail_deadlock();
      }
      kick(&main_thread);
    }
    dev_wait_here();
    gather(1);
    dev_busy();
    if (here->idle) {
      here->idle = 0;
      __atomic_sub_fetch(&idle_threads, 1, __ATOMIC_SEQ_CST);
    }
  }
}

static void borrows_paused(RainFiber *f, int dir);

#if RAIN_CHECK_LOCKS
// `Lock`s this thread holds (SPEC §9). Always 0 across a
// blocking call, since blocking with one held panics.
static _Thread_local int locks_held;

// A fiber that blocks holding a `Lock` lets another fiber of its thread
// call `acquire`, which never returns: on Linux the thread deadlocked, on
// macOS `os_unfair_lock` aborted.
__attribute__((noreturn)) static void fail_lock_blocked(void) {
  Panic p = {.code = "R0110", .fatal = 1};
  buf_cstr(&p.message,
           "a fiber blocked while holding a `Lock`: another fiber of this thread that takes it would wait forever "
           "(a `Lock` is for short sections that don't block; release it first)");
  panic_exit(&p);
}
#define CHECK_NO_LOCKS() \
  do {                    \
    if (locks_held) fail_lock_blocked(); \
  } while (0)
#else
#define CHECK_NO_LOCKS() ((void)0)
#endif

static void park(int why) {
  RainFiber *me = cur;
  CHECK_NO_LOCKS();
  // Paused inside its borrows: a conflict with one of them panics.
  if (me->nheld) borrows_paused(me, 1);
  me->state = F_PARKED;
  me->park = why;
  last_parked = me;
  schedule();
  if (me->nheld) borrows_paused(me, -1);
}

// Wakes a fiber waiting in `await_fiber` or `rain_scope_leave`, wherever
// it is.
static void ready_waiter(RainFiber *w, int64_t id, Thread *t) {
  if (t != here) send_msg(t, (Msg){M_READY, id, 0});
  else if (w->state == F_PARKED && (w->park == P_WAIT || w->park == P_LEAVE)) make_ready(w);
}

static void drop_result(RainFiber *f) {
  f->has_result = 0;
  if (f->drop) f->drop(fiber_result(f));
}

static void fiber_done(RainFiber *f) {
  rain_depth = 0;
  // A fiber that panicked has no value: its panic goes to whoever waits.
#if RAIN_UNWIND
  int value = !f->panic;
  if (f->panic) fiber_panicked(f);
#else
  int value = 1;
#endif
  // A socket deadline left in the heap (lazily) points at the fiber.
  if (f->timer >= 0) remove_timer(f->timer);
  __atomic_sub_fetch(&here->load, 1, __ATOMIC_RELAXED);
  RainFiber *w;
  if (f->remote) {
    // Its handles are on another thread: decide what goes under the lock.
    fiber_lock(f);
    f->has_result = value;
    int drop = value && (f->failed ? !f->reserved : f->handles == 0);
    if (drop) f->has_result = 0;
    w = f->waiters;
    f->waiters = f->waiters_tail = 0;
    f->state = F_DONE;
    __atomic_store_n(&f->done, 1, __ATOMIC_RELEASE);
    fiber_unlock(f);
    if (drop && f->drop) f->drop(fiber_result(f));
  } else {
    f->state = F_DONE;
    f->has_result = value;
    // A value nothing will take goes now: an error after its scope's first,
    // or a value whose handle is gone.
    if (value && (f->failed ? !f->reserved : f->handles == 0)) drop_result(f);
    w = f->waiters;
    f->waiters = f->waiters_tail = 0;
  }
  while (w) {
    RainFiber *n = w->next_waiter;
    ready_waiter(w, w->id, w->home);
    w = n;
  }
  RainScope *s = f->scope;
  if (s && s->parallel) {
    // Read before counting down: once it's zero, the owner may end the
    // scope and free it.
    RainFiber *o = s->owner;
    int64_t oid = o->id;
    Thread *ot = s->home;
    if (__atomic_sub_fetch(&s->live, 1, __ATOMIC_ACQ_REL) == 0) ready_waiter(o, oid, ot);
  } else if (s && --s->live == 0 && s->owner->state == F_PARKED && s->owner->park == P_LEAVE) {
    make_ready(s->owner);
  }
  Group *g = f->group;
  if (g) {
    // Read before counting down: once it's zero, the waiter may go on.
    RainFiber *w = g->waiter;
    int64_t wid = g->waiter_id;
    Thread *wt = w->home;
    if (__atomic_sub_fetch(&g->remaining, 1, __ATOMIC_SEQ_CST) == 0) {
      if (wt != here) send_msg(wt, (Msg){M_GROUP, wid, 0});
      else if (w->state == F_PARKED && w->park == P_GROUP) make_ready(w);
    }
  }
  if (f->prev) f->prev->next = f->next;
  else all_head = f->next;
  if (f->next) f->next->prev = f->prev;
  else all_tail = f->prev;
  zombie = f;
  schedule();
  abort();
}

static void fiber_start(void) {
#if RAIN_ASAN
  asan_arrived();
#endif
  arrived();
  RainFiber *f = cur;
  if (!here->ran) __atomic_store_n(&here->ran, 1, __ATOMIC_RELAXED);
  if (f->task) f->task(f->task_env, f->task_i);
  else f->entry(f->args, fiber_result(f));
  fiber_done(f);
}

// --- locks ---

// A `Lock` (std/os/channel.rn): a mutex for short sections that don't block
// the fiber, so a fiber never waits for one held on its own thread.
#if defined(__APPLE__)
typedef os_unfair_lock RainOsLock;
#else
typedef pthread_mutex_t RainOsLock;
#endif

// With RAIN_CHECK_LOCKS, a lock also knows the thread holding it (the
// address of its `locks_held`), so a second `acquire` there panics.
typedef struct RainLock {
  RainOsLock os;
#if RAIN_CHECK_LOCKS
  int *owner;
#endif
  // A fiber panicked holding it (SPEC §9): `acquire` panics (R0114) until
  // `clear_poison`.
  int poisoned;
} RainLock;

void *rain_lock_new(void) {
  RainLock *l = heap_alloc(sizeof *l);
#if defined(__APPLE__)
  l->os = OS_UNFAIR_LOCK_INIT;
#else
  pthread_mutex_init(&l->os, 0);
#endif
#if RAIN_CHECK_LOCKS
  l->owner = 0;
#endif
  l->poisoned = 0;
  return l;
}

static void lock_unlock(RainLock *l) {
#if RAIN_CHECK_LOCKS
  if (__atomic_load_n(&l->owner, __ATOMIC_RELAXED) == &locks_held) {
    __atomic_store_n(&l->owner, (int *)0, __ATOMIC_RELAXED);
    locks_held--;
  }
#endif
#if defined(__APPLE__)
  os_unfair_lock_unlock(&l->os);
#else
  pthread_mutex_unlock(&l->os);
#endif
}

#if RAIN_UNWIND
__attribute__((noreturn)) static void fail_poisoned(const char *what);

// Forgets a lock the running fiber held (the newest such first).
static void lock_forget(RainLock *l) {
  RainFiber *f = cur;
  for (int i = f->nlocks - 1; i >= 0; i--)
    if (f->locks[i] == l) {
      memmove(f->locks + i, f->locks + i + 1, (size_t)(f->nlocks - i - 1) * sizeof *f->locks);
      f->nlocks--;
      return;
    }
}

// A panic releases and poisons the locks the fiber took since its
// innermost `call_catching` (all of them, outside one), so the frames it
// unwinds can block, and no other fiber sees what it was changing.
static void locks_poison(RainFiber *f, int from) {
  while (f->nlocks > from) {
    RainLock *l = f->locks[--f->nlocks];
    __atomic_store_n(&l->poisoned, 1, __ATOMIC_RELEASE);
    lock_unlock(l);
  }
}
#endif

int32_t rain_lock_poisoned(void *p) { return __atomic_load_n(&((RainLock *)p)->poisoned, __ATOMIC_ACQUIRE); }
void rain_lock_clear_poison(void *p) { __atomic_store_n(&((RainLock *)p)->poisoned, 0, __ATOMIC_RELEASE); }

void rain_lock_acquire(void *p) {
  RainLock *l = p;
#if RAIN_CHECK_LOCKS
  if (__atomic_load_n(&l->owner, __ATOMIC_RELAXED) == &locks_held) {
    Panic e = {.code = "R0110"};
    buf_cstr(&e.message, "`acquire` of a `Lock` this thread already holds would wait forever (a `Lock` isn't reentrant)");
    panic_exit(&e);
  }
#endif
#if defined(__APPLE__)
  os_unfair_lock_lock(&l->os);
#else
  pthread_mutex_lock(&l->os);
#endif
#if RAIN_CHECK_LOCKS
  __atomic_store_n(&l->owner, &locks_held, __ATOMIC_RELAXED);
  locks_held++;
#endif
#if RAIN_UNWIND
  if (__atomic_load_n(&l->poisoned, __ATOMIC_ACQUIRE)) {
    lock_unlock(l);
    fail_poisoned("can't `acquire` the `Lock`: a fiber panicked while holding it, so what it guards may be half-changed");
  }
  RainFiber *f = cur;
  if (f->nlocks == f->locks_cap) {
    f->locks_cap = f->locks_cap ? f->locks_cap * 2 : 4;
    f->locks = realloc(f->locks, (size_t)f->locks_cap * sizeof *f->locks);
    if (!f->locks) out_of_memory();
  }
  f->locks[f->nlocks++] = l;
#endif
}

void rain_lock_release(void *p) {
#if RAIN_UNWIND
  lock_forget(p);
#endif
  lock_unlock(p);
}

void rain_lock_free(void *l) {
#if RAIN_UNWIND
  lock_forget(l);
#endif
#if !defined(__APPLE__)
  pthread_mutex_destroy(&((RainLock *)l)->os);
#endif
  heap_free(l, sizeof(RainLock));
}

// --- what generated code calls ---

static void start_workers(void);

RainScope *rain_scope_enter(int64_t has_timeout, int64_t ns, int64_t parallel) {
  RainScope *s = heap_alloc(sizeof *s);
  s->parent = current_scope(cur);
  s->owner = cur;
  s->home = here;
  s->id = (++here->scope_seq) * SCOPE_ID_SPAN + here->index;
  s->prev_opened = cur->opened;
  s->timer = -1;
  if (parallel) {
    // With one thread it's a plain scope.
    start_workers();
    if (__atomic_load_n(&nthreads, __ATOMIC_SEQ_CST) > 1) {
      s->parallel = 1;
      // Cancelling a scope around it must reach this one's fibers.
      for (RainScope *x = s->parent; x; x = x->parent) {
        if (__atomic_load_n(&x->spread, __ATOMIC_ACQUIRE)) break;
        __atomic_store_n(&x->spread, 1, __ATOMIC_RELEASE);
      }
    }
  }
  cur->opened = s;
  if (has_timeout) add_timer(after_ns(ns > 0 ? ns : 0), 0, s);
  return s;
}

void rain_scope_cancel(RainScope *s) { cancel(s); }

#if RAIN_UNWIND
// A fiber the scope reserved (its first to fail or panic) is given back:
// it goes once no handle is left.
static void unreserve(RainFiber *f) {
  if (f->remote) {
    fiber_lock(f);
    f->reserved = 0;
    int gone = f->handles == 0 && f->released;
    fiber_unlock(f);
    if (gone) free_fiber(f);
    return;
  }
  f->reserved = 0;
  if (f->handles == 0 && f->state == F_DONE) free_fiber(f);
}
#endif

void rain_fiber_release(RainFiber *f);

// Waits for the scope's fibers and ends it: 0 if all went well, 1 if it
// timed out, 2 + site if a fiber failed; that fiber's handle (and site)
// are given back for the scope's value.
int64_t rain_scope_leave(RainScope *s, RainFiber **failed, int64_t *site) {
  if (__atomic_load_n(&s->live, __ATOMIC_ACQUIRE) > 0) {
    if (rain_barrier >= 0) fail_nested("wait for a scope's fibers");
    while (__atomic_load_n(&s->live, __ATOMIC_ACQUIRE) > 0) park(P_LEAVE);
  }
  cur->opened = s->prev_opened;
  if (s->timer >= 0) remove_timer(s->timer);
  int64_t st = 0;
  *failed = 0;
  *site = -1;
  if (s->failed) {
    RainFiber *f = s->failed;
    if (f->remote) fiber_lock(f);
    f->reserved = 0;
    f->handles++;
    if (f->remote) fiber_unlock(f);
    st = 2 + f->site;
    *failed = f;
    *site = f->site;
  }
  if (s->timed_out) st = 1;
#if RAIN_UNWIND
  // A fiber's panic nothing waited for: the scope's end panics with it,
  // after giving back what it held.
  struct RainPanicEx *e = s->panicked ? take_panic(s->panicked) : 0;
  if (s->panicked) unreserve(s->panicked);
  if (e) {
    if (*failed) {
      rain_fiber_release(*failed);
      *failed = 0;
    }
    heap_free(s, sizeof *s);
    panic_rethrow(e);
  }
#endif
  heap_free(s, sizeof *s);
  return st;
}

static RainFiber *new_fiber(Thread *home, RainScope *s, void (*entry)(void *, void *),
                            void *args, int64_t result_size, void (*drop)(void *),
                            int64_t site, uint32_t handles);
static Thread *next_worker(void);
static Thread *least_loaded(void);

RainFiber *rain_spawn(RainScope *s, void (*entry)(void *, void *), void *args,
                      int64_t result_size, void (*drop)(void *), int64_t site) {
  if (!s->parallel) {
    s->live++;
    RainFiber *f = new_fiber(here, s, entry, args, result_size, drop, site, 1);
    adopt(f);
    return f;
  }
  __atomic_add_fetch(&s->live, 1, __ATOMIC_ACQ_REL);
  Thread *t = least_loaded();
  RainFiber *f = new_fiber(t, s, entry, args, result_size, drop, site, 1);
  if (t == here) {
    adopt(f);
  } else {
    f->remote = 1;
    send_msg(t, (Msg){M_SPAWN, 0, f});
  }
  return f;
}

// A fiber outside any scope, on a worker thread; nothing holds a handle to
// it.
void rain_detach(void (*entry)(void *, void *), void *args, int64_t result_size,
                 void (*drop)(void *)) {
  start_workers();
  Thread *t = next_worker();
  RainFiber *f = new_fiber(t, 0, entry, args, result_size, drop, 0, 0);
  if (t == here) adopt(f);
  else send_msg(t, (Msg){M_SPAWN, 0, f});
}

// A fiber joins its thread's scheduler: ready after those already ready.
static void adopt(RainFiber *f) {
  f->prev = all_tail;
  f->next = 0;
  all_tail->next = f;
  all_tail = f;
  make_ready(f);
}

static RainFiber *new_fiber(Thread *home, RainScope *s, void (*entry)(void *, void *),
                            void *args, int64_t result_size, void (*drop)(void *),
                            int64_t site, uint32_t handles) {
  size_t head = (sizeof(RainFiber) + 15) & ~(size_t)15;
  RainFiber *f = heap_alloc(head + (size_t)result_size);
  f->id = __atomic_fetch_add(&next_id, 1, __ATOMIC_SEQ_CST);
  f->home = home;
  f->scope = s;
  f->handles = handles;
  f->site = (uint32_t)site;
  f->timer = -1;
  f->entry = entry;
  f->args = args;
  f->drop = drop;
  f->result_size = result_size;
  f->barrier = -1;
  __atomic_add_fetch(&home->load, 1, __ATOMIC_RELAXED);
  f->mem = new_stack();
  char *top = f->mem + GUARD_SIZE + STACK_SIZE + STACK_MEET;
  f->shadow = (const RainSite **)top;
  f->sp = ctx_init(top);
#if RAIN_TSAN
  f->tsan = __tsan_create_fiber(0);
#endif
#if RAIN_ASAN
  f->asan_bottom = f->mem + GUARD_SIZE;
  f->asan_size = STACK_SIZE + STACK_MEET;
#endif
  pthread_mutex_lock(&id_lock);
  id_put(f);
  pthread_mutex_unlock(&id_lock);
  return f;
}

// --- stack overflow reports ---
//
// Every native function probes its stack (ABI 9), so a frame that doesn't
// fit faults on the guard page below the stack instead of writing past it.
// The fault is reported as R0105, as the call-depth limit is, by a
// SIGSEGV/SIGBUS handler running on a stack of its own (`sigaltstack`,
// one per thread): when the faulting address is in the current fiber's
// guard (or just below the thread's own stack, for the main fiber),
// the handler writes the report and exits with 101. Any other fault gets
// the default action, as before (security review 2026-10-30, finding 17;
// 2026-11-02). Not under AddressSanitizer, which reports overflows itself,
// and not in libraries (`rain build --lib`), whose host owns its signals.
// The report is made on a stack that faulted mid-call, with the code that
// ran out of stack stopped wherever it was: it's written the way every
// panic is, which is safe unless the overflow hit inside malloc or the
// output buffer (then the report may be lost, and the program still dies:
// an alarm ends it if the report waits on a lock its own thread holds).
#if !RAIN_ASAN && !defined(RAIN_LIBRARY)
#define ALT_STACK_SIZE ((size_t)64 << 10)
// The lowest address of this thread's own stack (where the main fiber of
// the program's main thread runs): a fault in the pages just below it is
// an overflow too.
static _Thread_local char *own_stack_low;

static int in_guard(const char *a) {
  RainFiber *f = cur;
  if (f && f->mem) return a >= f->mem && a < f->mem + GUARD_SIZE;
  return own_stack_low && a < own_stack_low && a >= own_stack_low - GUARD_SIZE * 4;
}

// The call depth the faulting code was called with: generated functions
// take it as their first argument (ABI 2), and the fault is the stack
// probe in a function's prologue, before the argument register is reused.
// Checked against the shadow stack (every frame below it has a site), and
// otherwise the depth last published (`rain_depth`), a shorter but sure
// list of frames.
static int64_t fault_depth(void *uc) {
  uint64_t d = 0;
#if defined(__APPLE__) && defined(__aarch64__)
  d = ((ucontext_t *)uc)->uc_mcontext->__ss.__x[0];
#elif defined(__APPLE__) && defined(__x86_64__)
  d = ((ucontext_t *)uc)->uc_mcontext->__ss.__rdi;
#elif defined(__linux__) && defined(__aarch64__)
  d = ((ucontext_t *)uc)->uc_mcontext.regs[0];
#elif defined(__linux__) && defined(__x86_64__)
#ifndef REG_RDI
  // glibc names the registers only under _GNU_SOURCE (see pthread_getattr_np
  // below); RDI is index 8 of gregs on x86_64 (sys/ucontext.h).
#define REG_RDI 8
#endif
  d = (uint64_t)((ucontext_t *)uc)->uc_mcontext.gregs[REG_RDI];
#else
  (void)uc;
#endif
  if (d >= 1 && d <= RAIN_MAX_DEPTH) {
    int ok = 1;
    for (uint64_t i = 0; i < d && ok; i++) ok = rain_stack_base[i] != 0;
    if (ok) return (int64_t)d;
  }
  return rain_depth;
}

static void on_fault(int sig, siginfo_t *info, void *uc) {
  if (info->si_code != SI_USER && in_guard(info->si_addr)) {
    // The report takes locks (the output's, the allocator's for a big
    // block, malloc's) that the code which ran out of stack may hold: the
    // program would then wait forever instead of ending. SIGALRM's default
    // action ends it in 2 seconds if the report hasn't by then.
    alarm(2);
    rain_depth = fault_depth(uc);
    // On the signal's own stack, with the code that overflowed stopped
    // anywhere: it can't unwind (as Rust aborts on a stack overflow).
    Panic p = {.code = "R0105", .fatal = 1};
    buf_cstr(&p.message, "the stack overflowed: a call needed more stack than was left, "
                         "usually large values kept in deep recursion");
    panic_exit(&p);
  }
  // Not an overflow: what the fault would have done without this handler
  // (the instruction runs again and faults with the default action).
  signal(sig, SIG_DFL);
  if (info->si_code == SI_USER) raise(sig);
}

#if !defined(__APPLE__)
// A GNU extension (glibc and musl have it), not declared without
// _GNU_SOURCE, which would change other declarations here.
extern int pthread_getattr_np(pthread_t thread, pthread_attr_t *attr);
#endif

// Called by each thread that runs Rain code, as it starts.
static void guard_thread_init(void) {
  void *p = mmap(0, ALT_STACK_SIZE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
  if (p != MAP_FAILED) {
    stack_t ss = {.ss_sp = p, .ss_size = ALT_STACK_SIZE, .ss_flags = 0};
    if (sigaltstack(&ss, 0) != 0) munmap(p, ALT_STACK_SIZE);
  }
  pthread_t self = pthread_self();
#if defined(__APPLE__)
  own_stack_low = (char *)pthread_get_stackaddr_np(self) - pthread_get_stacksize_np(self);
#else
  pthread_attr_t a;
  if (pthread_getattr_np(self, &a) == 0) {
    void *addr;
    size_t size;
    if (pthread_attr_getstack(&a, &addr, &size) == 0) own_stack_low = addr;
    pthread_attr_destroy(&a);
  }
#endif
}

// Installs the handler (once, for the process).
static void guard_init(void) {
  struct sigaction sa;
  memset(&sa, 0, sizeof sa);
  sa.sa_sigaction = on_fault;
  sa.sa_flags = SA_SIGINFO | SA_ONSTACK;
  sigemptyset(&sa.sa_mask);
  sigaction(SIGSEGV, &sa, 0);
  sigaction(SIGBUS, &sa, 0);
}
#else
static void guard_thread_init(void) {}
#endif

// --- worker threads ---

static pthread_once_t workers_once = PTHREAD_ONCE_INIT;
static int next_placement;

static void *worker_main(void *arg) {
  Thread *t = arg;
  here = t;
  register_counter();
  guard_thread_init();
  // The thread's own stack, which runs nothing but the scheduler.
  RainFiber *base = calloc(1, sizeof *base);
  if (!base) out_of_memory();
  base->id = -1;
  base->home = t;
  base->barrier = -1;
  base->timer = -1;
  base->state = F_RUNNING;
  cur = base;
  idle_fiber = base;
  all_head = all_tail = last_parked = base;
  t->all = &all_head;
  arena_stack = 0;
  arena_saved = 0;
  rain_stack_base = 0;
  dev_busy();
  for (;;) {
    base->state = F_PARKED;
    base->park = P_IDLE;
    schedule();
  }
  return 0;
}

static void spawn_workers(void) {
  int n = 0;
  env_read();
  const char *env = getenv("RAIN_THREADS");
  if (env) n = atoi(env);
  env_done();
  if (n <= 0) n = (int)sysconf(_SC_NPROCESSORS_ONLN);
  if (n < 1) n = 1;
  if (n > MAX_THREADS) n = MAX_THREADS;
  for (int i = 1; i < n; i++) {
    Thread *t = calloc(1, sizeof *t);
    if (!t) out_of_memory();
    pthread_mutex_init(&t->lock, 0);
    t->wake_fd = -1;
    t->index = i;
    poller_init(t);
    threads[i] = t;
  }
  // Counted before they start, so each sees how many threads there are.
  __atomic_store_n(&nthreads, n, __ATOMIC_SEQ_CST);
  for (int i = 1; i < n; i++) {
    pthread_t th;
    pthread_attr_t attr;
    pthread_attr_init(&attr);
    pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
    if (pthread_create(&th, &attr, worker_main, threads[i]) != 0) {
      // Nothing has been sent to these yet: fewer threads, then.
      __atomic_store_n(&nthreads, i, __ATOMIC_SEQ_CST);
      break;
    }
  }
}

static void start_workers(void) { pthread_once(&workers_once, spawn_workers); }

// Whether fibers may be placed on `t` from this thread. In a library,
// `main_thread` belongs to the first thread that called an export and runs
// fibers only while that thread is inside one: only it places fibers there.
static int lib_thread_runs(Thread *t) {
#ifdef RAIN_LIBRARY
  return t != &main_thread || here == &main_thread;
#else
  (void)t;
  return 1;
#endif
}

// Where a parallel scope's next fiber goes: the thread with the fewest
// unfinished fibers, the next in turn on a tie (the counts may be a moment
// old; it's a balance, not a promise).
static Thread *least_loaded(void) {
  int n = __atomic_load_n(&nthreads, __ATOMIC_SEQ_CST);
  int start = (int)((unsigned)__atomic_fetch_add(&next_placement, 1, __ATOMIC_RELAXED) % (unsigned)n);
  Thread *best = 0;
  int64_t least = INT64_MAX;
  // An export thread places fibers on itself and the workers.
  if (here->exported) {
    best = here;
    least = __atomic_load_n(&here->load, __ATOMIC_RELAXED);
  }
  for (int i = 0; i < n && least > 0; i++) {
    Thread *t = threads[(start + i) % n];
    if (!lib_thread_runs(t)) continue;
    int64_t l = __atomic_load_n(&t->load, __ATOMIC_RELAXED);
    if (l < least) {
      best = t;
      least = l;
    }
  }
  return best;
}

// Where the next detached fiber goes: the workers in turn (this thread if
// there are none).
static Thread *next_worker(void) {
  int n = __atomic_load_n(&nthreads, __ATOMIC_SEQ_CST);
  if (n == 1) return here;
  int i = __atomic_fetch_add(&next_placement, 1, __ATOMIC_SEQ_CST);
  return threads[1 + i % (n - 1)];
}

// `par_map`: runs task(env, i) for each i in [0, n), each in its own
// fiber, and waits for all of them.
// `out` holds the values, `elem` bytes each, which `drop` drops (or null):
// if an element's fiber panicked, the others' values are dropped once all
// are done, and this fiber panics again with the first panic.
void rain_par_map(int64_t n, void (*task)(void *, int64_t), void *env, char *out, int64_t elem,
                  void (*drop)(void *)) {
  if (n <= 0) return;
  if (rain_barrier >= 0) fail_nested("wait for `par_map`");
  start_workers();
  Group g = {n, cur, cur->id};
#if RAIN_UNWIND
  g.n = n;
#else
  (void)out;
  (void)elem;
  (void)drop;
#endif
  // Element i goes to thread i (in turn, starting with this one).
  int nt = __atomic_load_n(&nthreads, __ATOMIC_SEQ_CST);
  int me = 0;
  while (me < nt && threads[me] != here) me++;
  for (int64_t i = 0; i < n; i++) {
    Thread *t = threads[(me + i) % nt];
    if (!lib_thread_runs(t)) t = here;
    RainFiber *f = new_fiber(t, 0, 0, 0, 0, 0, 0, 0);
    f->task = task;
    f->task_env = env;
    f->task_i = i;
    f->group = &g;
    if (t == here) adopt(f);
    else send_msg(t, (Msg){M_SPAWN, 0, f});
  }
  while (__atomic_load_n(&g.remaining, __ATOMIC_SEQ_CST) > 0) park(P_GROUP);
#if RAIN_UNWIND
  if (g.panic) {
    for (int64_t i = 0; drop && i < n; i++)
      if (!(g.panicked[i / 8] & (1 << (i % 8)))) drop(out + i * elem);
    free(g.panicked);
    panic_rethrow(g.panic);
  }
#endif
}

void rain_fiber_fail(void) {
  cur->failed = 1;
  RainScope *s = cur->scope;
  if (!s) return;
  if (s->parallel) {
    // The first to fail, on whichever thread, is the scope's.
    RainFiber *none = 0;
    if (__atomic_compare_exchange_n(&s->failed, &none, cur, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) {
      if (cur->remote) fiber_lock(cur);
      cur->reserved = 1;
      if (cur->remote) fiber_unlock(cur);
    }
  } else if (!s->failed) {
    s->failed = cur;
    cur->reserved = 1;
  }
  cancel(s);
}

static void await_fiber(RainFiber *f) {
  if (!f->remote) {
    if (f->state == F_DONE) return;
    if (rain_barrier >= 0) fail_nested("wait for a fiber");
    cur->next_waiter = 0;
    if (f->waiters_tail) f->waiters_tail->next_waiter = cur;
    else f->waiters = cur;
    f->waiters_tail = cur;
    // A message meant for an earlier wait (a parallel scope's last fiber
    // waking its owner once that's over) may wake it early.
    while (f->state != F_DONE) park(P_WAIT);
    return;
  }
  fiber_lock(f);
  if (f->done) {
    fiber_unlock(f);
    return;
  }
  if (rain_barrier >= 0) {
    fiber_unlock(f);
    fail_nested("wait for a fiber");
  }
  cur->next_waiter = 0;
  if (f->waiters_tail) f->waiters_tail->next_waiter = cur;
  else f->waiters = cur;
  f->waiters_tail = cur;
  fiber_unlock(f);
  // Woken by a message from its thread, which comes once; a stray one (from
  // a scope that's over) only makes it look again.
  while (!__atomic_load_n(&f->done, __ATOMIC_ACQUIRE)) park(P_WAIT);
}

// Drops a handle to a remote fiber; whether the record can go.
static int remote_unhandle(RainFiber *f) {
  fiber_lock(f);
  int gone = --f->handles == 0 && !f->reserved && f->released;
  fiber_unlock(f);
  return gone;
}

// Waits for the fiber and moves its value to `out`, consuming the handle.
// A fiber that panicked passes its panic on: `wait` panics again with it
// in the waiting fiber (SPEC §7).
void rain_fiber_wait(RainFiber *f, void *out) {
  await_fiber(f);
#if RAIN_UNWIND
  struct RainPanicEx *e = take_panic(f);
  if (!e) memcpy(out, fiber_result(f), (size_t)f->result_size);
#else
  memcpy(out, fiber_result(f), (size_t)f->result_size);
#endif
  if (f->remote) {
    fiber_lock(f);
    f->has_result = 0;
    fiber_unlock(f);
    if (remote_unhandle(f)) free_fiber(f);
  } else {
    f->has_result = 0;
    if (--f->handles == 0 && !f->reserved) free_fiber(f);
  }
#if RAIN_UNWIND
  if (e) panic_rethrow(e);
#endif
}

// Waits for the fiber; whether it failed. One that panicked panics here
// (its handle is dropped as this fiber unwinds).
int32_t rain_fiber_join(RainFiber *f) {
  await_fiber(f);
#if RAIN_UNWIND
  struct RainPanicEx *e = take_panic(f);
  if (e) panic_rethrow(e);
#endif
  return f->failed;
}

// A handle is dropped.
void rain_fiber_release(RainFiber *f) {
  if (f->remote) {
    fiber_lock(f);
    int last = --f->handles == 0 && !f->reserved;
    int done = f->done;
    // Not done yet: it drops its value itself when it ends, seeing no
    // handle, and its thread frees it.
    int drop = last && done && f->has_result;
    if (drop) f->has_result = 0;
    int gone = last && done && f->released;
    fiber_unlock(f);
    if (drop && f->drop) f->drop(fiber_result(f));
    if (gone) free_fiber(f);
    return;
  }
  if (--f->handles != 0 || f->state != F_DONE || f->reserved) return;
  if (f->has_result) drop_result(f);
  free_fiber(f);
}

int32_t rain_sched_sleep(int64_t ns) {
  if (cancelled(cur)) return 1;
  if (ns <= 0) return 0;
#if RAIN_TEST_WORLD
  test_world_sleep(ns);
#endif
  if (rain_barrier >= 0) {
    sleep_ns(ns);
    return 0;
  }
  add_timer(after_ns(ns), cur, 0);
  park(P_SLEEP);
  int w = cur->woke;
  cur->woke = W_NONE;
  return w == W_CANCELLED;
}

int32_t rain_sched_park(void) {
  if (cancelled(cur)) return 1;
  if (cur->permit) {
    cur->permit = 0;
    return 0;
  }
  if (rain_barrier >= 0) fail_nested("park");
  park(P_PARK);
  int w = cur->woke;
  cur->woke = W_NONE;
  return w == W_CANCELLED;
}

// A parked fiber wakes; one that isn't parked keeps a permit, so its next
// park returns at once (and a wake can't be lost between threads).
static void local_unpark(RainFiber *f) {
  if (f->state == F_PARKED && f->park == P_PARK) wake(f, W_UNPARKED);
  else if (f->state != F_DONE) f->permit = 1;
}

void rain_sched_unpark(int64_t id) {
  pthread_mutex_lock(&id_lock);
  RainFiber *f = id_get(id);
  Thread *t = f ? f->home : 0;
  int use = f && t == here && mine_to_use(f);
  pthread_mutex_unlock(&id_lock);
  if (!f) return;
  if (t != here) send_msg(t, (Msg){M_UNPARK, id, 0});
  else if (use) local_unpark(f);
}

// Frees what the main thread's scheduler keeps (its timer heap lives in
// thread-local storage, which goes with the thread).
static void sched_end(void) {
  free(timers);
  timers = 0;
  ntimers = timers_cap = nlazy = 0;
}

// Sets up the main thread's scheduler.
static void sched_init(void) {
  poller_init(&main_thread);
  pthread_mutex_lock(&id_lock);
  id_put(&main_fiber);
  pthread_mutex_unlock(&id_lock);
}

int64_t rain_sched_current(void) { return cur->id; }


// ----- `Shared` borrows (SPEC §9) -----
//
// A block's flag: bit 63 while lent for changing, the number of readers in
// bits 0-31, and in bits 32-62 how many of its holders are paused inside
// their borrow (parked or yielding: a borrowed value's method may block).
// Each fiber lists the flags it holds and counts itself paused on each of
// them while it waits (`borrows_paused`), so a conflicting borrow can tell
// which kind of holder it meets:
// - the running fiber itself (the same statement): it could never end;
// - a fiber paused inside its borrow, on any thread: a borrow held across
//   a blocking call, which may wait for the very fiber that conflicts; and
// - fibers running on other threads, which end their borrows soon.
// The first two panic (R0109), as dev mode does on its one thread, so the
// outcome doesn't depend on where fibers were placed; only the third
// waits: the fiber spins, then lets the thread's other fibers run, then
// sleeps briefly between checks. The list is the fiber's, not the
// thread's (no per-thread state across a blocking call, SPEC §9).

// Bit 62 is the poison (SPEC §9): a fiber panicked while lent the value for
// changing. A borrow of a poisoned value fails the quick path and panics
// (R0114) on the slow one.
#define BORROW_WRITER ((uint64_t)1 << 63)
#define BORROW_PAUSED ((uint64_t)1 << 32)
#define BORROW_PAUSED_MASK (((uint64_t)1 << 62) - BORROW_PAUSED)

static int try_borrow(int64_t *flag, int writable) {
  uint64_t *f = (uint64_t *)flag;
  if (writable) {
    uint64_t zero = 0;
    return __atomic_compare_exchange_n(f, &zero, BORROW_WRITER, 0, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST);
  }
  uint64_t n = __atomic_load_n(f, __ATOMIC_SEQ_CST);
  while (!(n & (BORROW_WRITER | BORROW_POISON)))
    if (__atomic_compare_exchange_n(f, &n, n + 1, 1, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST)) return 1;
  return 0;
}

static int holds(const RainFiber *f, const int64_t *flag) {
  for (int i = f->nheld - 1; i >= 0; i--)
    if (f->held[i] == flag) return 1;
  return 0;
}

// The fiber is about to pause (+1) or goes on (-1) holding its borrows.
static void borrows_paused(RainFiber *f, int dir) {
  for (int i = 0; i < f->nheld; i++) {
    uint64_t *g = (uint64_t *)f->held[i];
    if (dir > 0) __atomic_add_fetch(g, BORROW_PAUSED, __ATOMIC_SEQ_CST);
    else __atomic_sub_fetch(g, BORROW_PAUSED, __ATOMIC_SEQ_CST);
  }
}

// Lets the thread's other ready fibers run, coming back after them.
static void yield_fiber(void) {
  RainFiber *me = cur;
  CHECK_NO_LOCKS();
  if (me->nheld) borrows_paused(me, 1);
  make_ready(me);
  last_parked = me;
  schedule();
  if (me->nheld) borrows_paused(me, -1);
}

static void borrow_check_poison(int64_t *flag, int writable) {
#if RAIN_UNWIND
  if (__atomic_load_n((uint64_t *)flag, __ATOMIC_SEQ_CST) & BORROW_POISON)
    fail_poisoned(writable ? "can't `borrow_mut`: a fiber panicked while changing the value, so it may be half-changed"
                           : "can't `borrow`: a fiber panicked while changing the value, so it may be half-changed");
#else
  (void)flag;
  (void)writable;
#endif
}

static void borrow_wait(int64_t *flag, int writable) {
  for (int64_t round = 0;; round++) {
    if (try_borrow(flag, writable)) return;
    borrow_check_poison(flag, writable);
    if (holds(cur, flag)) fail_borrow(writable, 1);
    // A holder paused inside its borrow, or (one thread) nobody running
    // elsewhere who could end it.
    if ((__atomic_load_n((uint64_t *)flag, __ATOMIC_SEQ_CST) & BORROW_PAUSED_MASK) ||
        __atomic_load_n(&nthreads, __ATOMIC_SEQ_CST) == 1)
      fail_borrow(writable, 0);
    if (round < 64) {
#if defined(__aarch64__)
      __asm__ volatile("yield");
#elif defined(__x86_64__)
      __asm__ volatile("pause");
#endif
    } else if (rain_barrier >= 0 || cur == idle_fiber) {
      // Inside `finalize` or a constant's initializer the fiber can't
      // switch: the thread sleeps a moment instead.
      sleep_ns(20000);
    } else if (round < 128 && ready_head) {
      yield_fiber();
    } else {
      // Up to a millisecond at a time; a cancellation wakes it early, and
      // it simply looks again.
      int64_t k = round < 128 ? 0 : round - 128;
      int64_t ns = k >= 7 ? 1000000 : (int64_t)10000 << k;
      add_timer(now_ns() + ns, cur, 0);
      park(P_SLEEP);
      cur->woke = W_NONE;
    }
  }
}

void *rain_borrow(char *h, int32_t writable, int64_t depth) {
  int64_t *flag = (int64_t *)(h + 16);
  if (dev_is_agent) {
    // `rain dev`'s eval, while the program is stopped: nothing it waits
    // for could end.
    if (!try_borrow(flag, writable)) {
      borrow_check_poison(flag, writable);
      fail_borrow(writable, 0);
    }
    return writable ? (void *)((uintptr_t)h | 1) : h;
  }
  if (!try_borrow(flag, writable)) {
    // A panic report or `rain dev` reads the depth from the global.
    rain_depth = depth;
    borrow_wait(flag, writable);
  }
  RainFiber *f = cur;
  if (f->nheld == f->held_cap) {
    f->held_cap = f->held_cap ? f->held_cap * 2 : 4;
    f->held = realloc(f->held, (size_t)f->held_cap * sizeof *f->held);
    if (!f->held) out_of_memory();
  }
  f->held[f->nheld++] = flag;
  return writable ? (void *)((uintptr_t)h | 1) : h;
}

void rain_unborrow(void *g) {
  uintptr_t i = (uintptr_t)g;
  uint64_t *flag = (uint64_t *)((char *)(i & ~(uintptr_t)1) + 16);
  if (i & 1) __atomic_and_fetch(flag, ~BORROW_WRITER, __ATOMIC_SEQ_CST);
  else __atomic_sub_fetch(flag, 1, __ATOMIC_SEQ_CST);
  if (dev_is_agent) return;
  RainFiber *f = cur;
  for (int k = f->nheld - 1; k >= 0; k--)
    if (f->held[k] == (int64_t *)flag) {
      f->held[k] = f->held[--f->nheld];
      break;
    }
}

int32_t rain_sched_cancelled(void) { return cancelled(cur); }

#if RAIN_UNWIND
// ----- unwinding (SPEC §7) -----
//
// A panic on a spawned fiber, or inside a `call_catching`, unwinds instead
// of ending the program: `panic_exit` makes a `RainPanicEx` and hands it to
// the system's unwinder (libunwind on macOS, libgcc_s on Linux), which
// calls `rain_personality` for each Rain frame. Every function that owns
// something to drop has a landing pad (codegen_llvm, `ir.rs`): it ends the
// scopes the function began (`rain_scope_unwind`), drops its values (a
// `borrow_mut` guard poisons its value: `rain_unborrow_unwind`), leaves its
// arena blocks (`rain_arena_unwind`) and resumes. A fiber's entry thunk
// catches the panic (`rain_fiber_caught`), the fiber ends, and its panic
// goes to whoever waits for it; `call_catching` catches it as a `Panic`
// value (`rain_catch_panic`). The main fiber, a library's export threads,
// `finalize`, constants' initializers and a panic while unwinding don't
// unwind: they end the program as before (`panic_unwinds`).

#define RAIN_EXC_CLASS 0x5241494e50414e43ULL  // "RAINPANC"

// DWARF exception-header pointer encodings, as LLVM writes them in a
// function's LSDA (its call-site table, `.gcc_except_table`).
enum {
  EH_OMIT = 0xff,
  EH_ABSPTR = 0x00,
  EH_ULEB128 = 0x01,
  EH_UDATA2 = 0x02,
  EH_UDATA4 = 0x03,
  EH_UDATA8 = 0x04,
  EH_SLEB128 = 0x09,
  EH_SDATA2 = 0x0A,
  EH_SDATA4 = 0x0B,
  EH_SDATA8 = 0x0C,
  EH_PCREL = 0x10,
  EH_FUNCREL = 0x40,
  EH_INDIRECT = 0x80,
};

static uintptr_t eh_uleb(const uint8_t **p) {
  uintptr_t v = 0;
  unsigned shift = 0;
  uint8_t b;
  do {
    b = *(*p)++;
    if (shift < 8 * sizeof v) v |= (uintptr_t)(b & 0x7f) << shift;
    shift += 7;
  } while (b & 0x80);
  return v;
}

static intptr_t eh_sleb(const uint8_t **p) {
  uintptr_t v = 0;
  unsigned shift = 0;
  uint8_t b;
  do {
    b = *(*p)++;
    if (shift < 8 * sizeof v) v |= (uintptr_t)(b & 0x7f) << shift;
    shift += 7;
  } while (b & 0x80);
  if (shift < 8 * sizeof v && (b & 0x40)) v |= ~(uintptr_t)0 << shift;
  return (intptr_t)v;
}

// Reads a value in encoding `enc`; `func` is the function's start, for
// function-relative values. Only the encodings LLVM writes are known.
static uintptr_t eh_read(const uint8_t **p, uint8_t enc, uintptr_t func) {
  const uint8_t *at = *p;
  uintptr_t v;
  switch (enc & 0x0f) {
    case EH_ABSPTR: memcpy(&v, at, sizeof v); *p += sizeof v; break;
    case EH_ULEB128: v = eh_uleb(p); break;
    case EH_SLEB128: v = (uintptr_t)eh_sleb(p); break;
    case EH_UDATA2: { uint16_t x; memcpy(&x, at, 2); *p += 2; v = x; break; }
    case EH_UDATA4: { uint32_t x; memcpy(&x, at, 4); *p += 4; v = x; break; }
    case EH_UDATA8: { uint64_t x; memcpy(&x, at, 8); *p += 8; v = (uintptr_t)x; break; }
    case EH_SDATA2: { int16_t x; memcpy(&x, at, 2); *p += 2; v = (uintptr_t)(intptr_t)x; break; }
    case EH_SDATA4: { int32_t x; memcpy(&x, at, 4); *p += 4; v = (uintptr_t)(intptr_t)x; break; }
    case EH_SDATA8: { int64_t x; memcpy(&x, at, 8); *p += 8; v = (uintptr_t)x; break; }
    default: abort();
  }
  if (v) {
    switch (enc & 0x70) {
      case 0: break;
      case EH_PCREL: v += (uintptr_t)at; break;
      case EH_FUNCREL: v += func; break;
      default: abort();
    }
    if (enc & EH_INDIRECT) v = *(const uintptr_t *)v;
  }
  return v;
}

// The personality of every Rain function with a landing pad: finds the
// call the frame is in in its LSDA's call-site table. A landing pad that
// catches (a fiber's entry, `call_catching`: `catch ptr null`) stops the
// search; one that only cleans up (drops) runs as the panic passes. A
// call the table doesn't list can't unwind (`nounwind`): the search fails,
// and the panic ends the program, as Rust's does there.
_Unwind_Reason_Code rain_personality(int version, _Unwind_Action actions, uint64_t cls,
                                     struct _Unwind_Exception *ex, struct _Unwind_Context *ctx) {
  if (version != 1) return _URC_FATAL_PHASE1_ERROR;
  const uint8_t *lsda = (const uint8_t *)_Unwind_GetLanguageSpecificData(ctx);
  if (!lsda) return _URC_CONTINUE_UNWIND;
  int before = 0;
  uintptr_t ip = _Unwind_GetIPInfo(ctx, &before);
  if (!before) ip--;
  uintptr_t func = _Unwind_GetRegionStart(ctx);
  uintptr_t lp_start = func;
  uint8_t enc = *lsda++;
  if (enc != EH_OMIT) lp_start = eh_read(&lsda, enc, func);
  uint8_t ttype = *lsda++;
  if (ttype != EH_OMIT) (void)eh_uleb(&lsda);
  uint8_t cs_enc = *lsda++;
  uintptr_t cs_len = eh_uleb(&lsda);
  const uint8_t *end = lsda + cs_len, *action_table = end;
  uintptr_t pad = 0, action = 0;
  int found = 0;
  while (lsda < end) {
    // Offsets from the function's start, in the call-site encoding's
    // format only.
    uintptr_t start = eh_read(&lsda, cs_enc & 0x0f, func);
    uintptr_t len = eh_read(&lsda, cs_enc & 0x0f, func);
    uintptr_t lp = eh_read(&lsda, cs_enc & 0x0f, func);
    uintptr_t act = eh_uleb(&lsda);
    if (ip < func + start) break;
    if (ip < func + start + len) {
      pad = lp ? lp_start + lp : 0;
      action = act;
      found = 1;
      break;
    }
  }
  if (!found) return (actions & _UA_SEARCH_PHASE) ? _URC_FATAL_PHASE1_ERROR : _URC_FATAL_PHASE2_ERROR;
  if (!pad) return _URC_CONTINUE_UNWIND;
  int catches = 0;
  if (action) {
    const uint8_t *a = action_table + action - 1;
    catches = eh_sleb(&a) > 0;
  }
  // Another language's exception passes through, dropping on the way.
  if (cls != RAIN_EXC_CLASS) catches = 0;
  if (actions & _UA_SEARCH_PHASE) return catches ? _URC_HANDLER_FOUND : _URC_CONTINUE_UNWIND;
  if (catches && (actions & _UA_FORCE_UNWIND)) return _URC_CONTINUE_UNWIND;
  _Unwind_SetGR(ctx, __builtin_eh_return_data_regno(0), (uintptr_t)ex);
  _Unwind_SetGR(ctx, __builtin_eh_return_data_regno(1), (uintptr_t)catches);
  _Unwind_SetIP(ctx, pad);
  return _URC_INSTALL_CONTEXT;
}

static void panic_ex_free(RainPanicEx *e) {
  if (!e) return;
  buf_free(&e->report);
  buf_free(&e->code);
  buf_free(&e->message);
  buf_free(&e->text);
  free(e);
}

static void panic_ex_cleanup(_Unwind_Reason_Code r, struct _Unwind_Exception *ue) {
  (void)r;
  panic_ex_free((RainPanicEx *)ue);
}

// What a landing pad that catches got: a Rain panic (anything else can't
// be caught: it ends the program).
static RainPanicEx *panic_ex_of(void *x) {
  struct _Unwind_Exception *ue = x;
  if (ue->exception_class != RAIN_EXC_CLASS) {
    static const char msg[] = "rain: a foreign exception reached a Rain fiber's entry\n";
    (void)!write(2, msg, sizeof msg - 1);
    abort();
  }
  return (RainPanicEx *)ue;
}

// Shows a panic's report while the program goes on (a detached fiber's).
static void panic_print(RainPanicEx *e) {
  out_flush();
#if !defined(RAIN_LIBRARY)
  if (e->relative && dev_send_panic(e->report.ptr, e->report.len)) return;
#endif
  pthread_mutex_lock(&panic_lock);
  write_all(2, e->report.ptr, e->report.len);
  pthread_mutex_unlock(&panic_lock);
}

// Whether a panic on the running fiber unwinds it: on a spawned fiber, or
// inside a `call_catching`, unless it's inside `finalize` or a constant's
// initializer (`rain_barrier`), already unwinding (Rust's double panic), or
// on `rain dev`'s command thread. Everything else ends the program, as a
// panic did before 2026-11-04.
static void panic_show_unwinding(void) {
  RainFiber *f = cur;
  if (!f->unwinding || !f->in_flight) return;
  RainPanicEx *e = f->in_flight;
  f->in_flight = 0;
  if (e->relative) {
#if !defined(RAIN_LIBRARY)
    dev_send_panic(e->report.ptr, e->report.len);
#endif
  } else {
    pthread_mutex_lock(&panic_lock);
    write_all(2, e->report.ptr, e->report.len);
    static const char note[] = "a second panic happened while unwinding from this one (in a `finalize`), which ends the program:\n\n";
    write_all(2, note, sizeof note - 1);
    pthread_mutex_unlock(&panic_lock);
  }
}

static int panic_unwinds(void) {
  RainFiber *f = cur;
  if (rain_barrier >= 0 || f->unwinding || dev_is_agent) return 0;
  return f->catches > 0 || f->mem != 0;
}

// A panic starting to unwind this fiber: a detached fiber's report shows
// now (nothing waits for it); one whose scope or `par_map` waits for it,
// or that a `call_catching` takes, shows only if it ends the program. In
// `rain dev`, a `call_catching`'s is shown too, rendered.
static void panic_announce(RainPanicEx *e) {
  RainFiber *f = cur;
  if (f->catches == 0 && !f->scope && !f->group) panic_print(e);
#if !defined(RAIN_LIBRARY)
  else if (f->catches > 0 && e->relative) dev_send_panic(e->report.ptr, e->report.len);
#endif
}

__attribute__((noreturn)) static void panic_throw(RainPanicEx *e) {
  RainFiber *f = cur;
  // Locks it took are released (and poisoned) now, so the frames it
  // unwinds can block (a scope waits for its fibers).
  locks_poison(f, f->catch_top ? f->catch_top->locks : 0);
  f->unwinding = 1;
  f->in_flight = e;
#if RAIN_ASAN
  // The frames below the landing pad that runs are gone.
  __asan_handle_no_return();
#endif
  _Unwind_RaiseException(&e->ue);
  // Nothing takes it: a frame in the way can't unwind.
  f->unwinding = 0;
  f->in_flight = 0;
  panic_end(&e->report, e->relative);
}

__attribute__((noreturn)) static void panic_unwind(Panic *p, Buf *report, int relative, int64_t n) {
  RainPanicEx *e = calloc(1, sizeof *e);
  if (!e) out_of_memory();
  e->ue.exception_class = RAIN_EXC_CLASS;
  e->ue.exception_cleanup = panic_ex_cleanup;
  e->report = *report;
  *report = (Buf){0};
  e->relative = relative;
  buf_cstr(&e->code, p->code);
  buf_add(&e->message, p->message.ptr, p->message.len);
  panic_text(p, 0, n, &e->text);
  buf_free(&p->message);
  buf_free(&p->values);
  panic_announce(e);
  panic_throw(e);
}

// The waiting fiber panics again with a fiber's panic (`wait`, a scope's
// end, `par_map`), the same report.
__attribute__((noreturn)) static void panic_rethrow(RainPanicEx *e) {
  out_flush();
  alloc_level = 0;
  if (!panic_unwinds()) panic_end(&e->report, e->relative);
  panic_announce(e);
  panic_throw(e);
}

// Takes a finished fiber's panic, if it has one.
static RainPanicEx *take_panic(RainFiber *f) {
  if (f->remote) fiber_lock(f);
  RainPanicEx *e = f->panic;
  f->panic = 0;
  if (f->remote) fiber_unlock(f);
  return e;
}

static pthread_mutex_t group_lock = PTHREAD_MUTEX_INITIALIZER;

// A fiber ended by a panic (in `fiber_done`, before anything that waits is
// woken): a `par_map` element's panic goes to its group, the first panic
// of a scope's fibers is the scope's and cancels the others (as a failure
// does), and a detached fiber's is done with (its report was shown).
static void fiber_panicked(RainFiber *f) {
  Group *g = f->group;
  RainScope *s = f->scope;
  if (g) {
    RainPanicEx *e = f->panic;
    f->panic = 0;
    pthread_mutex_lock(&group_lock);
    if (!g->panicked) {
      g->panicked = calloc((size_t)(g->n + 7) / 8, 1);
      if (!g->panicked) out_of_memory();
    }
    g->panicked[f->task_i / 8] |= (unsigned char)(1 << (f->task_i % 8));
    if (!g->panic) {
      g->panic = e;
      e = 0;
    }
    pthread_mutex_unlock(&group_lock);
    panic_ex_free(e);
    return;
  }
  if (!s) {
    panic_ex_free(f->panic);
    f->panic = 0;
    return;
  }
  if (s->parallel) {
    RainFiber *none = 0;
    if (__atomic_compare_exchange_n(&s->panicked, &none, f, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) {
      if (f->remote) fiber_lock(f);
      f->reserved = 1;
      if (f->remote) fiber_unlock(f);
    }
  } else if (!s->panicked) {
    s->panicked = f;
    f->reserved = 1;
  }
  cancel(s);
}

// A fiber's entry thunk caught its panic: the fiber ends (`fiber_done`).
void rain_fiber_caught(void *x) {
  RainFiber *f = cur;
  f->panic = panic_ex_of(x);
  f->unwinding = 0;
  f->in_flight = 0;
  rain_barrier = -1;
}

// A function that begins scopes notes the innermost one at its start;
// its landing pad ends every scope begun since: each is cancelled, its
// fibers are waited for (they may borrow what the frame is about to drop),
// and what they left (values, panics) is dropped.
void *rain_scope_mark(void) { return cur->opened; }

void rain_scope_unwind(void *mark) {
  RainFiber *me = cur;
  while (me->opened && me->opened != mark) {
    RainScope *s = me->opened;
    cancel(s);
    while (__atomic_load_n(&s->live, __ATOMIC_ACQUIRE) > 0) park(P_LEAVE);
    me->opened = s->prev_opened;
    if (s->timer >= 0) remove_timer(s->timer);
    if (s->panicked) {
      panic_ex_free(take_panic(s->panicked));
      unreserve(s->panicked);
    }
    if (s->failed) {
      // Its value goes with its last handle.
      RainFiber *f = s->failed;
      if (f->remote) fiber_lock(f);
      f->handles++;
      if (f->remote) fiber_unlock(f);
      unreserve(f);
      rain_fiber_release(f);
    }
    heap_free(s, sizeof *s);
  }
}

// A `borrow_mut` guard dropped by a landing pad poisons its value (SPEC
// §9): the panic may have left it half-changed. A `borrow`'s doesn't.
void rain_unborrow_unwind(void *g) {
  if (!g) return;
  uintptr_t i = (uintptr_t)g;
  if (i & 1) __atomic_or_fetch((uint64_t *)((char *)(i & ~(uintptr_t)1) + 16), BORROW_POISON, __ATOMIC_SEQ_CST);
  rain_unborrow(g);
}


void rain_catch_enter(RainCatch *c) {
  RainFiber *f = cur;
  c->prev = f->catch_top;
  c->opened = f->opened;
  c->barrier = rain_barrier;
  c->arenas = arena_top;
  c->level = alloc_level;
  c->locks = f->nlocks;
  f->catch_top = c;
  f->catches++;
}

void rain_catch_leave(RainCatch *c) {
  RainFiber *f = cur;
  f->catch_top = c->prev;
  f->catches--;
}

// The panic `call_catching` caught, as a `Panic` (`code`, `message`,
// `report`: three `String`s at `out`).
void rain_catch_panic(void *x, RainCatch *c, RainStr *out) {
  RainPanicEx *e = panic_ex_of(x);
  RainFiber *f = cur;
  f->catch_top = c->prev;
  f->catches--;
  f->unwinding = 0;
  f->in_flight = 0;
  // The frames it unwound put these back; this is in case one couldn't.
  rain_scope_unwind(c->opened);
  rain_arena_unwind(c->arenas, c->level);
  rain_barrier = c->barrier;
  str_from(&out[0], e->code.ptr, e->code.len);
  str_from(&out[1], e->message.ptr, e->message.len);
  str_from(&out[2], e->text.ptr, e->text.len);
  panic_ex_free(e);
}

// A poisoned `Shared` value or `Lock` was used (R0114).
__attribute__((noreturn)) static void fail_poisoned(const char *what) {
  Panic p = {.code = "R0114"};
  buf_cstr(&p.message, what);
  buf_cstr(&p.message, " (it's poisoned: call `clear_poison` once it's checked)");
  panic_exit(&p);
}
#endif

// ----- network I/O (SPEC §9) -----
//
// The interpreter makes the same calls (interpreter-final:crates/interp/src/os.rs). Codes: a
// descriptor or count, -1 when the call would have to wait, -2 for a host
// that doesn't resolve, -(1000 + errno) for other failures.

static int64_t net_fail(void) {
  return errno == EAGAIN || errno == EWOULDBLOCK ? -1 : -(1000 + (int64_t)errno);
}

static void net_option(int fd, int level, int name) {
  int one = 1;
  setsockopt(fd, level, name, &one, sizeof one);
}

static void net_nonblocking(int fd) {
  fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK);
  fcntl(fd, F_SETFD, FD_CLOEXEC);
}

static void net_no_sigpipe(int fd) {
#ifdef SO_NOSIGPIPE
  net_option(fd, SOL_SOCKET, SO_NOSIGPIPE);
#else
  (void)fd;
#endif
}

// ----- host-name lookups on helper threads -----
//
// `getaddrinfo` blocks until the resolver answers, which may take as long
// as the DNS server it asks likes. So a lookup by name runs on a helper
// thread while the fiber that asked waits in the scheduler, as Rust's
// tokio runs it on its blocking pool:
// a scope's timeout or cancelling
// reaches the fiber at once, and the thread's other fibers go on.
//
// - Helpers start when a lookup finds none idle, up to `dns_max` (512, as
//   tokio's pool; `RAIN_DNS_THREADS` sets it); past that, lookups queue in
//   the order asked. A helper with nothing to do for 10 seconds ends.
// - A job is the one record the fiber and its helper share, from plain
//   `malloc` (it may outlive the fiber, and the leak check counts only
//   what the program allocates). Its `state` changes under `dns_lock`:
//   queued, running, then done (the helper wakes the fiber: `M_RESOLVED`
//   to its thread) or abandoned (the fiber gave up while it ran: the
//   helper frees the job and its answer itself). A fiber that gives up
//   on a queued job takes it out of the queue and frees it; one that
//   finds it done frees it and the answer. The helper never touches the
//   fiber, only its thread's inbox (thread records are never freed).
// - An address written as one (what `inet_pton` reads) is looked up
//   right here: `getaddrinfo` answers it without asking anyone.
// - Program exit doesn't wait for helpers.
// - A forked child (a `rain dev` snapshot) has no helpers: lookups that
//   were running are queued again, and helpers start for them when it
//   becomes the program (`dns_resume`) or at its next lookup.

typedef struct DnsJob {
  struct DnsJob *prev, *next;  // in the queue or the running list
  int state;
  int passive;
  int err;  // getaddrinfo's result, once done
  struct addrinfo *res;
  Thread *home;  // the waiting fiber's thread, and its id
  int64_t fiber;
  char host[256], port[24];
} DnsJob;

enum { DNS_QUEUED, DNS_RUNNING, DNS_DONE, DNS_ABANDONED };
// A lookup the fiber gave up on (`dns_lookup`'s result).
#define DNS_CANCELLED (-1000000)
#define DNS_MAX 512
#define DNS_IDLE_SECONDS 10

static pthread_mutex_t dns_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t dns_cond = PTHREAD_COND_INITIALIZER;
static DnsJob *dns_head, *dns_tail;  // queued, oldest first
static DnsJob *dns_running;          // being looked up
static int dns_queued, dns_helpers, dns_idle, dns_max;
static pthread_once_t dns_once = PTHREAD_ONCE_INIT;

static void dns_unlink(DnsJob **head, DnsJob **tail, DnsJob *j) {
  if (j->prev) j->prev->next = j->next;
  else *head = j->next;
  if (j->next) j->next->prev = j->prev;
  else if (tail) *tail = j->prev;
  j->prev = j->next = 0;
}

static void dns_push_front(DnsJob **head, DnsJob **tail, DnsJob *j) {
  j->prev = 0;
  j->next = *head;
  if (*head) (*head)->prev = j;
  else if (tail) *tail = j;
  *head = j;
}

// The call itself, as it always was: the resolver reads settings from the
// environment (glibc's RES_OPTIONS, LOCALDOMAIN, HOSTALIASES).
static int dns_ask(const char *host, const char *port, int passive, struct addrinfo **res) {
  struct addrinfo hints = {0};
  hints.ai_family = AF_UNSPEC;
  hints.ai_socktype = SOCK_STREAM;
  if (passive) hints.ai_flags = AI_PASSIVE;
  *res = 0;
  env_read();
  int r = getaddrinfo(host, port, &hints, res);
  env_done();
  if (r != 0) *res = 0;
  return r;
}

static void *dns_helper(void *arg) {
  (void)arg;
  pthread_mutex_lock(&dns_lock);
  for (;;) {
    while (!dns_head) {
      struct timespec until;
      clock_gettime(CLOCK_REALTIME, &until);
      until.tv_sec += DNS_IDLE_SECONDS;
      dns_idle++;
      int r = pthread_cond_timedwait(&dns_cond, &dns_lock, &until);
      dns_idle--;
      if (r == ETIMEDOUT && !dns_head) {
        dns_helpers--;
        pthread_mutex_unlock(&dns_lock);
        return 0;
      }
    }
    DnsJob *j = dns_head;
    dns_unlink(&dns_head, &dns_tail, j);
    dns_queued--;
    j->state = DNS_RUNNING;
    dns_push_front(&dns_running, 0, j);
    pthread_mutex_unlock(&dns_lock);
    struct addrinfo *res;
    int err = dns_ask(j->host, j->port, j->passive, &res);
    pthread_mutex_lock(&dns_lock);
    dns_unlink(&dns_running, 0, j);
    if (j->state == DNS_ABANDONED) {
      if (res) freeaddrinfo(res);
      free(j);
      continue;
    }
    j->res = res;
    j->err = err;
    j->state = DNS_DONE;
    // Sent holding the lock, so a fork (which takes it first) never comes
    // between a job done and its fiber told.
    send_msg(j->home, (Msg){M_RESOLVED, j->fiber, 0});
  }
}

// A forked child has no helpers: what they were looking up is queued
// again (the oldest first), and what they had given up on goes.
static void dns_fork_prepare(void) { pthread_mutex_lock(&dns_lock); }
static void dns_fork_parent(void) { pthread_mutex_unlock(&dns_lock); }
static void dns_fork_child(void) {
  int busy = dns_running != 0;
  while (dns_running) {
    DnsJob *j = dns_running;
    dns_unlink(&dns_running, 0, j);
    if (j->state == DNS_ABANDONED) {
      free(j);
      continue;
    }
    j->state = DNS_QUEUED;
    dns_push_front(&dns_head, &dns_tail, j);
    dns_queued++;
  }
  dns_helpers = dns_idle = 0;
  pthread_cond_t fresh = PTHREAD_COND_INITIALIZER;
  dns_cond = fresh;
  // A helper inside `getaddrinfo` held the environment's lock for
  // reading, and never lets go here: `ENV.set` would wait forever.
  if (busy) {
    pthread_rwlock_t unlocked = PTHREAD_RWLOCK_INITIALIZER;
    env_lock = unlocked;
  }
  pthread_mutex_unlock(&dns_lock);
}

static void dns_init(void) {
  int n = 0;
  env_read();
  const char *v = getenv("RAIN_DNS_THREADS");
  if (v) n = atoi(v);
  env_done();
  dns_max = n > 0 ? n : DNS_MAX;
  pthread_atfork(dns_fork_prepare, dns_fork_parent, dns_fork_child);
}

static int dns_start_helper(void) {
  pthread_t th;
  pthread_attr_t attr;
  pthread_attr_init(&attr);
  pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
  // Signals go to the program's own threads.
  sigset_t all, was;
  sigfillset(&all);
  pthread_sigmask(SIG_SETMASK, &all, &was);
  int r = pthread_create(&th, &attr, dns_helper, 0);
  pthread_sigmask(SIG_SETMASK, &was, 0);
  pthread_attr_destroy(&attr);
  return r == 0;
}

// Helpers for the queued jobs that no idle helper will take, up to the
// cap; with `dns_lock` held. How many to start (after letting go).
static int dns_wanted(void) {
  int n = 0;
  while (dns_queued > dns_idle + n && dns_helpers + n < dns_max) n++;
  dns_helpers += n;
  return n;
}

// Starts `n` helpers (counted already); how many started. When one
// can't, the queue waits for those running (and with none running, the
// lookup asks itself: dns_lookup).
static int dns_start(int n) {
  for (int i = 0; i < n; i++)
    if (!dns_start_helper()) {
      pthread_mutex_lock(&dns_lock);
      dns_helpers -= n - i;
      pthread_mutex_unlock(&dns_lock);
      return i;
    }
  return n;
}

// In a `rain dev` snapshot's copy that becomes the program: helpers for
// the lookups queued again at the fork.
static void dns_resume(void) {
  if (!dns_max) return;
  pthread_mutex_lock(&dns_lock);
  int n = dns_wanted();
  pthread_mutex_unlock(&dns_lock);
  (void)dns_start(n);
}

// Whether `host` is an address as it's written: `getaddrinfo` reads it
// without asking a resolver (and reads the same forms itself), so it's
// asked right here. Other numeric forms (`127.1`, `0x7f.1`, a zone) go to
// a helper like a name, which reads them as before.
static int dns_numeric(const char *host) {
  unsigned char b[16];
  return inet_pton(AF_INET, host, b) == 1 || inet_pton(AF_INET6, host, b) == 1;
}

// `host:port` to addresses (`AI_PASSIVE` for a listener): getaddrinfo's
// result (0, with `*res` to free with `freeaddrinfo`), or DNS_CANCELLED
// when the fiber's scope was cancelled first. A name is looked up on a
// helper while this fiber waits in the scheduler; inside `finalize` or a
// constant's initializer, which can't park, and on `rain dev`'s command
// thread, it blocks the thread as before.
static int dns_lookup(const RainStr *host, int64_t port, int passive, struct addrinfo **res) {
  *res = 0;
  char h[256], p[24];
  if (host->len >= (int64_t)sizeof h) return EAI_NONAME;
  // A port past 65535 isn't one: glibc's getaddrinfo keeps its low 16
  // bits, so 73637 would reach 8101 past a check on the number (as in
  // GHSA-6q3x-6xhw-wfxp; security audit 2026-11-14). `connect_ip` already
  // refuses it.
  if (port < 0 || port > 65535) return EAI_SERVICE;
  memcpy(h, host->ptr, (size_t)host->len);
  h[host->len] = 0;
  snprintf(p, sizeof p, "%lld", (long long)port);
  if (dns_numeric(h) || rain_barrier >= 0 || dev_is_agent) return dns_ask(h, p, passive, res);
  if (cancelled(cur)) return DNS_CANCELLED;
  pthread_once(&dns_once, dns_init);
  DnsJob *j = calloc(1, sizeof *j);
  if (!j) out_of_memory();
  memcpy(j->host, h, sizeof h);
  memcpy(j->port, p, sizeof p);
  j->passive = passive;
  j->home = here;
  j->fiber = cur->id;
  pthread_mutex_lock(&dns_lock);
  j->state = DNS_QUEUED;
  j->prev = dns_tail;
  if (dns_tail) dns_tail->next = j;
  else dns_head = j;
  dns_tail = j;
  dns_queued++;
  int lone = dns_helpers == 0;
  int start = dns_wanted();
  if (dns_idle) pthread_cond_signal(&dns_cond);
  pthread_mutex_unlock(&dns_lock);
  if (dns_start(start) == 0 && lone) {
    // No helper is running and none could start (out of threads): ask
    // here, blocking the thread, as before helpers.
    pthread_mutex_lock(&dns_lock);
    int mine = j->state == DNS_QUEUED && dns_helpers == 0;
    if (mine) {
      dns_unlink(&dns_head, &dns_tail, j);
      dns_queued--;
    }
    pthread_mutex_unlock(&dns_lock);
    if (mine) {
      free(j);
      return dns_ask(h, p, passive, res);
    }
  }
  // Wait until the helper says it's done; any other wake checks again,
  // and a cancelled scope gives up.
  dns_waiting++;
  int err = DNS_CANCELLED, gave_up = 0;
  for (;;) {
    pthread_mutex_lock(&dns_lock);
    int state = j->state;
    if (state == DNS_DONE) {
      *res = j->res;
      err = j->err;
    } else if (gave_up) {
      if (state == DNS_QUEUED) {
        dns_unlink(&dns_head, &dns_tail, j);
        dns_queued--;
      } else {
        j->state = DNS_ABANDONED;  // the helper frees it
      }
    }
    pthread_mutex_unlock(&dns_lock);
    if (state == DNS_DONE) {
      free(j);
      break;
    }
    if (gave_up) {
      if (state == DNS_QUEUED) free(j);
      break;
    }
    park(P_RESOLVE);
    int w = cur->woke;
    cur->woke = W_NONE;
    if (w == W_CANCELLED || cancelled(cur)) gave_up = 1;
  }
  dns_waiting--;
  if (gave_up && *res) {
    freeaddrinfo(*res);
    *res = 0;
  }
  return gave_up ? DNS_CANCELLED : err;
}

static struct addrinfo *net_resolve(const RainStr *host, int64_t port, int passive, int *cancelled_out) {
  struct addrinfo *res;
  int r = dns_lookup(host, port, passive, &res);
  *cancelled_out = r == DNS_CANCELLED;
  return r == 0 ? res : 0;
}

// Bytes of a character split between reads, by descriptor, in chunks that
// never move (any thread may read one while another adds a chunk).
typedef struct Carry {
  unsigned char len, b[3];
  // The last read took all there was (it was short): the next would fail
  // with EAGAIN, so it's skipped (rain_net_read).
  unsigned char drained;
} Carry;
#define CARRY_CHUNK 1024
#define CARRY_CHUNKS 4096
static Carry *carry_chunks[CARRY_CHUNKS];
static pthread_mutex_t carry_lock = PTHREAD_MUTEX_INITIALIZER;

static Carry *carry_of(int64_t fd) {
  size_t c = (size_t)fd / CARRY_CHUNK;
  if (c >= CARRY_CHUNKS) out_of_memory();
  Carry *chunk = __atomic_load_n(&carry_chunks[c], __ATOMIC_ACQUIRE);
  if (!chunk) {
    pthread_mutex_lock(&carry_lock);
    chunk = carry_chunks[c];
    if (!chunk) {
      chunk = calloc(CARRY_CHUNK, sizeof *chunk);
      if (!chunk) out_of_memory();
      __atomic_store_n(&carry_chunks[c], chunk, __ATOMIC_RELEASE);
    }
    pthread_mutex_unlock(&carry_lock);
  }
  return &chunk[(size_t)fd % CARRY_CHUNK];
}

#if RAIN_TSAN
void __tsan_acquire(void *addr);
void __tsan_release(void *addr);
#endif

// A descriptor just made (accepted, connected, a pair): its carry starts
// empty. Its number may have been another socket's, closed on another
// thread; the kernel orders the close before the number's reuse, which
// ThreadSanitizer is told.
static void carry_fresh(int64_t fd) {
  Carry *c = carry_of(fd);
#if RAIN_TSAN
  __tsan_acquire(c);
#endif
  c->len = c->drained = 0;
}

static void carry_closing(int64_t fd) {
  Carry *c = carry_of(fd);
  c->len = c->drained = 0;
#if RAIN_TSAN
  __tsan_release(c);
#endif
}

static _Thread_local int64_t net_status_last;
// A lookup's code when the fiber's scope was cancelled while it waited
// (`Net.listen`, `Net.connect`, `Net.status` after `Net.resolve`).
#define NET_CANCELLED (-3)

// A socket listening on `host:port`; with `reuse_port`, SO_REUSEPORT is
// set before the bind, so other sockets that set it too (in this process
// or another of the same user) can listen on the same port, and the
// system shares the connections among them (Linux spreads them evenly).
static int64_t net_listen(const RainStr *host, int64_t port, int reuse_port) {
  int stopped;
  struct addrinfo *a = net_resolve(host, port, 1, &stopped);
  if (!a) return stopped ? NET_CANCELLED : -2;
  int fd = socket(a->ai_family, SOCK_STREAM, 0);
  if (fd < 0) {
    int64_t r = net_fail();
    freeaddrinfo(a);
    return r;
  }
  net_option(fd, SOL_SOCKET, SO_REUSEADDR);
  if (reuse_port) {
#ifdef SO_REUSEPORT
    int one = 1;
    int set = setsockopt(fd, SOL_SOCKET, SO_REUSEPORT, &one, sizeof one);
#else
    int set = -1;
    errno = ENOPROTOOPT;
#endif
    if (set < 0) {
      int64_t r = net_fail();
      close(fd);
      freeaddrinfo(a);
      return r;
    }
  }
  if (bind(fd, a->ai_addr, a->ai_addrlen) < 0 || listen(fd, 1024) < 0) {
    int64_t r = net_fail();
    close(fd);
    freeaddrinfo(a);
    return r;
  }
  freeaddrinfo(a);
  net_nonblocking(fd);
  return fd;
}

int64_t rain_net_listen(const RainStr *host, int64_t port) { return net_listen(host, port, 0); }

// `Net.listen_reuse_port`: `Net.listen` with SO_REUSEPORT (net_listen).
int64_t rain_net_listen_reuse_port(const RainStr *host, int64_t port) { return net_listen(host, port, 1); }

int64_t rain_net_local_port(int64_t fd) {
  if (dev_dead_fd(fd)) fd = -1;
  struct sockaddr_storage addr;
  socklen_t len = sizeof addr;
  if (getsockname((int)fd, (struct sockaddr *)&addr, &len) < 0) return net_fail();
  if (addr.ss_family == AF_INET6) return ntohs(((struct sockaddr_in6 *)&addr)->sin6_port);
  return ntohs(((struct sockaddr_in *)&addr)->sin_port);
}

int64_t rain_net_accept(int64_t fd) {
  if (dev_dead_fd(fd)) fd = -1;
  int c = accept((int)fd, 0, 0);
  if (c < 0) {
    int64_t r = net_fail();
    if (r == -1) io_read_drained((int)fd);
    return r;
  }
  net_nonblocking(c);
  net_option(c, IPPROTO_TCP, TCP_NODELAY);
  net_no_sigpipe(c);
  carry_fresh(c);
  return c;
}

// A non-blocking socket starting to connect to `addr`: its descriptor, or
// a negative code.
static int64_t net_connect_to(const struct sockaddr *addr, socklen_t len) {
  int fd = socket(addr->sa_family, SOCK_STREAM, 0);
  if (fd < 0) return net_fail();
  net_nonblocking(fd);
  net_option(fd, IPPROTO_TCP, TCP_NODELAY);
  net_no_sigpipe(fd);
  if (connect(fd, addr, len) < 0 && errno != EINPROGRESS) {
    int64_t r = net_fail();
    close(fd);
    return r;
  }
  carry_fresh(fd);
  return fd;
}

int64_t rain_net_connect(const RainStr *host, int64_t port) {
  int stopped;
  struct addrinfo *a = net_resolve(host, port, 0, &stopped);
  if (!a) return stopped ? NET_CANCELLED : -2;
  int64_t fd = net_connect_to(a->ai_addr, a->ai_addrlen);
  freeaddrinfo(a);
  return fd;
}

// `Net.connect_ip`: connects to an address given as its 4 (IPv4) or 16
// (IPv6) bytes, without asking the resolver, so the address a caller
// checked is the one it reaches.
int64_t rain_net_connect_ip(const RainArray *address, int64_t port) {
  struct sockaddr_storage ss;
  memset(&ss, 0, sizeof ss);
  socklen_t len;
  if (port < 1 || port > 65535) return -(1000 + (int64_t)EINVAL);
  if (address->len == 4) {
    struct sockaddr_in *in = (struct sockaddr_in *)&ss;
    in->sin_family = AF_INET;
    in->sin_port = htons((uint16_t)port);
    memcpy(&in->sin_addr, address->ptr, 4);
    len = sizeof *in;
  } else if (address->len == 16) {
    struct sockaddr_in6 *in6 = (struct sockaddr_in6 *)&ss;
    in6->sin6_family = AF_INET6;
    in6->sin6_port = htons((uint16_t)port);
    memcpy(&in6->sin6_addr, address->ptr, 16);
    len = sizeof *in6;
  } else {
    return -(1000 + (int64_t)EINVAL);
  }
#ifdef __APPLE__
  ((struct sockaddr *)&ss)->sa_len = (uint8_t)len;
#endif
  return net_connect_to((struct sockaddr *)&ss, len);
}

static void os_bytes(RainArray *out, const char *p, size_t n);

// `Net.resolve`: every address `host` resolves to, once each, in the
// resolver's order, as records of a length byte (4 or 16) and the
// address's bytes; `net_status_last` is 0, -2 when it doesn't resolve, or
// -3 when the fiber's scope was cancelled while it waited.
// The resolver is asked once: what a caller checks is what it connects
// to (`Net.connect_ip`), so a name can't resolve differently for the
// connect (DNS rebinding).
void rain_net_resolve(RainArray *out, const RainStr *host) {
  int stopped;
  struct addrinfo *res = net_resolve(host, 0, 0, &stopped);
  if (!res) {
    net_status_last = stopped ? NET_CANCELLED : -2;
    os_bytes(out, "", 0);
    return;
  }
  size_t cap = 0, n = 0;
  for (struct addrinfo *a = res; a; a = a->ai_next) cap += 17;
  unsigned char *buf = malloc(cap ? cap : 1);
  if (!buf) out_of_memory();
  for (struct addrinfo *a = res; a; a = a->ai_next) {
    unsigned char rec[17];
    if (a->ai_family == AF_INET) {
      rec[0] = 4;
      memcpy(rec + 1, &((struct sockaddr_in *)a->ai_addr)->sin_addr, 4);
    } else if (a->ai_family == AF_INET6) {
      rec[0] = 16;
      memcpy(rec + 1, &((struct sockaddr_in6 *)a->ai_addr)->sin6_addr, 16);
    } else {
      continue;
    }
    size_t size = 1 + (size_t)rec[0], seen = 0;
    for (size_t i = 0; i < n; i += 1 + (size_t)buf[i])
      if (buf[i] == rec[0] && memcmp(buf + i, rec, size) == 0) seen = 1;
    if (!seen) {
      memcpy(buf + n, rec, size);
      n += size;
    }
  }
  freeaddrinfo(res);
  net_status_last = n ? 0 : -2;
  os_bytes(out, (const char *)buf, n);
  free(buf);
}

int64_t rain_net_connect_result(int64_t fd) {
  if (dev_dead_fd(fd)) fd = -1;
  int e = 0;
  socklen_t len = sizeof e;
  if (getsockopt((int)fd, SOL_SOCKET, SO_ERROR, &e, &len) < 0) return net_fail();
  return e ? -(1000 + (int64_t)e) : 0;
}

// A buffer this thread keeps for reads, at least `cap` bytes, so a read
// costs no allocation of its own (only the text it becomes is allocated).
// It's freed when the thread ends.
static pthread_key_t scratch_key;
static pthread_once_t scratch_once = PTHREAD_ONCE_INIT;
static _Thread_local unsigned char *scratch;
static _Thread_local size_t scratch_cap;

static void scratch_key_init(void) { pthread_key_create(&scratch_key, free); }

static unsigned char *read_scratch(size_t cap) {
  if (cap <= scratch_cap) return scratch;
  pthread_once(&scratch_once, scratch_key_init);
  free(scratch);
  scratch_cap = cap < 16384 ? 16384 : cap;
  scratch = malloc(scratch_cap);
  if (!scratch) out_of_memory();
  pthread_setspecific(scratch_key, scratch);
  return scratch;
}

void rain_net_read(RainStr *out, int64_t fd, int64_t max) {
  // A negative descriptor is EBADF (it used to index `carry_of` as a huge
  // number); a read asks for at most 1 GiB, as `rain_os_fd_read` does.
  if (max > (1 << 30)) max = 1 << 30;
  if (fd < 0 || dev_dead_fd(fd)) {
    errno = EBADF;
    net_status_last = net_fail();
    Buf b = {0};
    buf_into(&b, out);
    return;
  }
  Carry *c = carry_of(fd);
  // After a short read, the next one would only say EAGAIN: it's skipped
  // (as tokio does), and the caller waits. That's safe because the wait
  // catches data that came since: kqueue checks for it when the one-shot
  // registration is made, and epoll's registration has seen it arrive.
  if (c->drained) {
    c->drained = 0;
    if (io_may_skip_read((int)fd)) {
      net_status_last = -1;
      Buf b = {0};
      buf_into(&b, out);
      return;
    }
  }
  size_t have = c->len, cap = have + (size_t)(max > 0 ? max : 0);
  unsigned char *buf = read_scratch(cap);
  memcpy(buf, c->b, have);
  size_t room = (size_t)(max > 0 ? max : 0);
  ssize_t n = read((int)fd, buf + have, room);
  Buf b = {0};
  if (n < 0) {
    net_status_last = net_fail();
    if (net_status_last == -1) io_read_drained((int)fd);
  } else {
    if (n > 0 && (size_t)n < room) {
      c->drained = 1;
      io_read_drained((int)fd);
    }
    size_t total = have + (size_t)n;
    size_t used = utf8_lossy(&b, buf, total, n == 0);
    c->len = (unsigned char)(total - used);
    memcpy(c->b, buf + used, c->len);
    net_status_last = n;
  }
  buf_into(&b, out);
}

int64_t rain_net_status(void) { return net_status_last; }

// `Net.peer_address`: the 4 (IPv4) or 16 (IPv6) bytes of the address a
// connected socket's peer has (`getpeername`), as the system gives it (an
// IPv4 client of an IPv6 listener is IPv4-mapped); empty if the call fails
// (not connected, not a socket) or the socket isn't IP (a Unix socket).
void rain_net_peer_address(RainArray *out, int64_t fd) {
  if (dev_dead_fd(fd)) fd = -1;
  struct sockaddr_storage addr;
  socklen_t len = sizeof addr;
  memset(&addr, 0, sizeof addr);
  if (getpeername((int)fd, (struct sockaddr *)&addr, &len) < 0) {
    os_bytes(out, "", 0);
  } else if (addr.ss_family == AF_INET) {
    os_bytes(out, (const char *)&((struct sockaddr_in *)&addr)->sin_addr, 4);
  } else if (addr.ss_family == AF_INET6) {
    os_bytes(out, (const char *)&((struct sockaddr_in6 *)&addr)->sin6_addr, 16);
  } else {
    os_bytes(out, "", 0);
  }
}

// `Net.peek_state`: what a connected socket has waiting, without reading
// it and without waiting: 0 when nothing is waiting and the peer hasn't
// closed (a receive would block), 1 when bytes are waiting (also part of a
// character a text read carries over), 2 when the peer has closed its side
// (the end of the stream), or a negative code (a reset connection, a bad
// descriptor). It asks the socket itself with MSG_PEEK, past the
// `drained` mark (a short read's guess that the next would block), so a
// pooled keep-alive connection the other side has closed since is seen.
int64_t rain_net_peek_state(int64_t fd) {
  if (fd < 0 || dev_dead_fd(fd)) return -(1000 + (int64_t)EBADF);
  if (carry_of(fd)->len) return 1;
  unsigned char byte;
  ssize_t n;
  do {
    n = recv((int)fd, &byte, 1, MSG_PEEK | MSG_DONTWAIT);
  } while (n < 0 && errno == EINTR);
  if (n > 0) return 1;
  if (n == 0) return 2;
  int64_t r = net_fail();
  return r == -1 ? 0 : r;
}

static void os_bytes(RainArray *out, const char *p, size_t n);

// `Net.read` for bytes: what a text read kept (part of a character) first,
// then up to `max` more; `rain_net_status` says what happened.
void rain_net_read_bytes(RainArray *out, int64_t fd, int64_t max) {
  if (max > (1 << 30)) max = 1 << 30;
  if (fd < 0 || dev_dead_fd(fd)) {
    errno = EBADF;
    net_status_last = net_fail();
    os_bytes(out, "", 0);
    return;
  }
  Carry *c = carry_of(fd);
  // A read after a short one is skipped, as for text (rain_net_read),
  // unless part of a character a text read kept is waiting.
  if (c->drained) {
    c->drained = 0;
    if (c->len == 0 && io_may_skip_read((int)fd)) {
      net_status_last = -1;
      os_bytes(out, "", 0);
      return;
    }
  }
  size_t have = c->len, room = (size_t)(max > 0 ? max : 0);
  unsigned char *buf = read_scratch(have + room);
  memcpy(buf, c->b, have);
  c->len = 0;
  ssize_t n = read((int)fd, buf + have, room);
  if (n < 0 && have == 0) {
    net_status_last = net_fail();
    if (net_status_last == -1) io_read_drained((int)fd);
    os_bytes(out, "", 0);
  } else {
    if (n > 0 && (size_t)n < room) {
      c->drained = 1;
      io_read_drained((int)fd);
    }
    size_t total = have + (size_t)(n > 0 ? n : 0);
    net_status_last = (int64_t)total;
    os_bytes(out, (const char *)buf, total);
  }
}

// --- one fiber per stream direction ---
//
// Per descriptor, the fiber (by id) waiting to read it, the one waiting to
// write it, and the one whose socket write is still under way (it wrote
// part, or found the buffer full, and hasn't written the rest),
// 2026-11-04. A second fiber
// waiting the same way, or writing while another's write is under way,
// panics (R0109), as a TLS socket's second user does: kqueue and epoll
// keep one waiter per socket and direction, so one of two readers never
// woke, and a second writer's bytes went into the middle of the first's.
// A fiber reading while another writes is fine. Claims are made with a
// compare-and-swap, so fibers on two threads are refused too; closing the
// descriptor clears them. In chunks made as they're needed and never
// freed, as the pollers' FdSlot.
typedef struct FdClaim {
  int64_t reader, writer, writing;
} FdClaim;
#define CLAIM_CHUNK 4096
#define CLAIM_CHUNKS 1024
static FdClaim *fd_claims[CLAIM_CHUNKS];

static FdClaim *fd_claim(int64_t fd, int make) {
  if (fd < 0 || fd / CLAIM_CHUNK >= CLAIM_CHUNKS) return 0;
  FdClaim **c = &fd_claims[fd / CLAIM_CHUNK];
  FdClaim *chunk = __atomic_load_n(c, __ATOMIC_ACQUIRE);
  if (!chunk && make) {
    FdClaim *fresh = calloc(CLAIM_CHUNK, sizeof *fresh);
    if (!fresh) out_of_memory();
    if (__atomic_compare_exchange_n(c, &chunk, fresh, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) chunk = fresh;
    else free(fresh);
  }
  return chunk ? &chunk[fd % CLAIM_CHUNK] : 0;
}

// What a claim is about, for the panic's message.
enum { CLAIM_READ, CLAIM_WAIT_WRITE, CLAIM_WRITING };

__attribute__((noreturn)) static void fail_stream_shared(int what) {
  Panic p = {.code = "R0109"};
  buf_cstr(&p.message,
           what == CLAIM_READ ? "can't wait to read the socket: another fiber is already waiting to read it"
           : what == CLAIM_WAIT_WRITE
               ? "can't wait to write to the socket: another fiber is already waiting to write to it"
               : "can't write to the socket: another fiber's write to it isn't finished, and the two would interleave");
  panic_exit(&p);
}

static int64_t *claim_slot(FdClaim *c, int what) {
  return what == CLAIM_READ ? &c->reader : what == CLAIM_WAIT_WRITE ? &c->writer : &c->writing;
}

// The running fiber takes `what` on `fd`, or panics if another has it.
static void claim_fd(int64_t fd, int what) {
  int64_t me = cur ? cur->id : 0;
  FdClaim *c = me ? fd_claim(fd, 1) : 0;
  if (!c) return;
  int64_t was = 0;
  if (!__atomic_compare_exchange_n(claim_slot(c, what), &was, me, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE) &&
      was != me)
    fail_stream_shared(what);
}

// The running fiber gives `what` on `fd` back, if it has it.
static void unclaim_fd(int64_t fd, int what) {
  int64_t me = cur ? cur->id : 0;
  FdClaim *c = me ? fd_claim(fd, 0) : 0;
  if (!c) return;
  int64_t was = me;
  __atomic_compare_exchange_n(claim_slot(c, what), &was, 0, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE);
}

// Called before a descriptor is closed: its number, reused, starts clean.
static void claims_closing(int64_t fd) {
  FdClaim *c = fd_claim(fd, 0);
  if (!c) return;
  __atomic_store_n(&c->reader, 0, __ATOMIC_RELEASE);
  __atomic_store_n(&c->writer, 0, __ATOMIC_RELEASE);
  __atomic_store_n(&c->writing, 0, __ATOMIC_RELEASE);
}

// Before a socket write: another fiber's write mustn't be under way. The
// running fiber's own claim, if it has it (0 if not), for write_done.
static int64_t write_starts(int64_t fd) {
  FdClaim *c = fd_claim(fd, 0);
  if (!c) return 0;
  int64_t w = __atomic_load_n(&c->writing, __ATOMIC_ACQUIRE);
  int64_t me = cur ? cur->id : 0;
  if (w && w != me) fail_stream_shared(CLAIM_WRITING);
  return w;
}

// After a socket write of `left` bytes that returned `r`: done, failed,
// or still under way (part written, or the buffer full).
static void write_done(int64_t fd, int64_t held, int64_t r, int64_t left) {
  if (r == left || r < -1) {
    if (held) unclaim_fd(fd, CLAIM_WRITING);
  } else {
    claim_fd(fd, CLAIM_WRITING);
  }
}

int64_t rain_net_write(int64_t fd, const RainStr *data, int64_t offset) {
  if (dev_dead_fd(fd)) fd = -1;
  if (offset < 0) offset = 0;
  if (offset > data->len) offset = data->len;
#ifdef MSG_NOSIGNAL
  int flags = MSG_NOSIGNAL;
#else
  int flags = 0;
#endif
  int64_t held = write_starts(fd);
  ssize_t n = send((int)fd, data->ptr + offset, (size_t)(data->len - offset), flags);
  int64_t r = n >= 0 ? (int64_t)n : net_fail();
  if (r == -1) io_write_blocked((int)fd);
  write_done(fd, held, r, data->len - offset);
  return r;
}

// `Net.write` for bytes (an `Array(UInt8)`).
int64_t rain_net_write_bytes(int64_t fd, const RainArray *data, int64_t offset) {
  if (dev_dead_fd(fd)) fd = -1;
  if (offset < 0) offset = 0;
  if (offset > data->len) offset = data->len;
#ifdef MSG_NOSIGNAL
  int flags = MSG_NOSIGNAL;
#else
  int flags = 0;
#endif
  int64_t held = write_starts(fd);
  ssize_t n = send((int)fd, (const char *)data->ptr + offset, (size_t)(data->len - offset), flags);
  int64_t r = n >= 0 ? (int64_t)n : net_fail();
  if (r == -1) io_write_blocked((int)fd);
  write_done(fd, held, r, data->len - offset);
  return r;
}

void rain_net_close(int64_t fd) {
  if (fd >= 0) carry_closing(fd);
  claims_closing(fd);
  if (dev_close_dead(fd)) return;
#if !RAIN_KQUEUE
  // Pollers forget the socket now: its number, reused, is registered again.
  fd_closing((int)fd);
#endif
  close((int)fd);
}

void rain_net_error_message(RainStr *out, int64_t code) {
  const char *m = code == -2                ? "unknown host"
                  : code == NET_CANCELLED   ? "host name lookup cancelled"
                  : code <= -1000           ? strerror((int)(-code - 1000))
                                            : "unknown error";
  str_from(out, m, strlen(m));
}

// Whether `fd` (from safe code: `Net.wait_readable(n)` takes any number)
// can't be waited on: negative, past `int`, or so large it isn't open. The
// epoll side indexes its registrations by number (io_reg), so -1 wrote
// before the array and a huge one overflowed its size; kqueue parked the
// fiber forever. A real descriptor that large needs a raised RLIMIT_NOFILE,
// and only those pay for the fcntl.
static int wait_bad_fd(int64_t fd) {
  if (fd < 0 || fd > 0x7fffffff) return 1;
  return fd >= (1 << 20) && fcntl((int)fd, F_GETFD) < 0;
}

// After a wait on `fd`: the fiber no longer waits. A write that was
// cancelled or timed out won't go on, so it isn't under way either.
static void waited(int64_t fd, int32_t write, int ready) {
  unclaim_fd(fd, write ? CLAIM_WAIT_WRITE : CLAIM_READ);
  if (write && !ready) unclaim_fd(fd, CLAIM_WRITING);
}

// Pauses this fiber until the socket is readable (or writable); whether it
// was cancelled.
int32_t rain_net_wait(int64_t fd, int32_t write) {
  if (cancelled(cur)) return 1;
  // Nothing to wait for: the next read or write fails.
  if (dev_dead_fd(fd) || wait_bad_fd(fd)) return 0;
  if (rain_barrier >= 0) fail_nested("wait for a socket");
#if !RAIN_KQUEUE
  // epoll's registration reports changes, so a socket that's ready
  // already is found here (kqueue's one-shot registration checks itself).
  if (io_ready((int)fd, write)) return 0;
#endif
  // One fiber waits on a socket each way (fd_claims).
  claim_fd(fd, write ? CLAIM_WAIT_WRITE : CLAIM_READ);
  // No deadline: a lazy one from an earlier wait is dropped when it fires.
  cur->io_deadline = 0;
  cur->io_fd = (int)fd;
  cur->io_write = write;
  io_arm(cur);
  io_waiting++;
  park(P_IO);
  int w = cur->woke;
  cur->woke = W_NONE;
  waited(fd, write, w != W_CANCELLED);
  return w == W_CANCELLED;
}

// The same with a deadline on the monotonic clock (`Os.clock_mono`, in
// nanoseconds): 0 when the socket is ready, 1 when the fiber was
// cancelled, 2 when the deadline passed first (security review, finding
// 23: what `Http::Server`'s timeouts are made of). The fiber waits on the
// socket and on a timer at once; whichever comes first takes it off the
// other (wake, gather).
int32_t rain_net_wait_until(int64_t fd, int32_t write, int64_t deadline) {
  if (cancelled(cur)) return 1;
  if (dev_dead_fd(fd) || wait_bad_fd(fd)) return 0;
  // 0 means "no deadline" inside (io_deadline); a deadline of 0 or less
  // has passed.
  if (deadline <= 0) deadline = 1;
  if (rain_barrier >= 0) fail_nested("wait for a socket");
#if !RAIN_KQUEUE
  if (io_ready((int)fd, write)) return 0;
#endif
  claim_fd(fd, write ? CLAIM_WAIT_WRITE : CLAIM_READ);
  // A deadline already past is found by the next gather, which reads the
  // clock anyway: no clock read here.
  cur->io_fd = (int)fd;
  cur->io_write = write;
  io_arm(cur);
  io_waiting++;
  cur->io_deadline = deadline;
  if (cur->timer >= 0 && cur->timer_lazy) {
    // An earlier wait's entry: one firing before this deadline is checked
    // then and moved; one firing after it is moved up now.
    if (timers[cur->timer].at > deadline) {
      timers[cur->timer].at = deadline;
      timer_up(cur->timer);
    }
  } else {
    add_timer(deadline, cur, 0);
    cur->timer_lazy = 1;
    nlazy++;
  }
  park(P_IO);
  int w = cur->woke;
  cur->woke = W_NONE;
  waited(fd, write, w != W_CANCELLED && w != W_TIMER);
  return w == W_CANCELLED ? 1 : w == W_TIMER ? 2 : 0;
}

// ----- UDP sockets -----
//
// Datagram sockets (for a DNS server, say): `Net.bind_udp`,
// `Net.receive_from`, `Net.send_to`, with the same codes as TCP's calls.
// A receive and a send allocate nothing: the receive fills the caller's
// `Array(UInt8)` up to the room it has (its capacity) and a
// `SocketAddress` in place, and the send reads them where they are. They
// wait through `rain_net_wait` like streams, so the rule of one fiber
// waiting each way per descriptor holds (fd_claims); `Net.duplicate`
// gives another fiber (on any thread) its own descriptor for the socket.
// A datagram goes out whole or not at all, so a send never claims the
// socket as a stream write under way does.
//
// On epoll, closing one of several descriptors for a socket (a
// duplicate) leaves its registration with the poller until the last one
// is closed (the kernel keys it by the open socket); its events carry the
// old generation, or find no fiber waiting, and are dropped (gather).

// `SocketAddress` as Rain lays it out (SPEC §3: fields in declared order,
// at natural alignment): the address as `IpAddress` keeps it (128 bits,
// an IPv4 address in its mapped form), the port, the IPv6 scope (an
// interface index; 0 for none) and the family (4 or 6).
typedef struct RainSockAddr {
  uint64_t high, low;
  int64_t port, scope, family;
} RainSockAddr;

static uint64_t be64_of(const unsigned char *p) {
  uint64_t v = 0;
  for (int i = 0; i < 8; i++) v = v << 8 | p[i];
  return v;
}

static void be64_to(unsigned char *p, uint64_t v) {
  for (int i = 7; i >= 0; i--) {
    p[i] = (unsigned char)v;
    v >>= 8;
  }
}

// A received sender's address into `out`; one of another family (none
// comes on an IP socket) is left as the unspecified IPv4 address.
static void sockaddr_to_rain(const struct sockaddr_storage *ss, RainSockAddr *out) {
  if (ss->ss_family == AF_INET6) {
    const struct sockaddr_in6 *in6 = (const struct sockaddr_in6 *)ss;
    const unsigned char *b = (const unsigned char *)&in6->sin6_addr;
    out->high = be64_of(b);
    out->low = be64_of(b + 8);
    out->port = ntohs(in6->sin6_port);
    out->scope = in6->sin6_scope_id;
    out->family = 6;
  } else {
    uint32_t v = 0;
    out->port = 0;
    if (ss->ss_family == AF_INET) {
      const struct sockaddr_in *in = (const struct sockaddr_in *)ss;
      v = ntohl(in->sin_addr.s_addr);
      out->port = ntohs(in->sin_port);
    }
    out->high = 0;
    out->low = 0xffff00000000ULL | v;
    out->scope = 0;
    out->family = 4;
  }
}

// `a` as a system address of family 4 or 6 (`as`): an IPv4 address as
// IPv4 or IPv4-mapped IPv6, an IPv6 one as IPv6 or, if it's IPv4-mapped,
// as IPv4. 0 if it can't be written that way or the port is out of range.
static socklen_t sockaddr_of_rain(const RainSockAddr *a, int as, struct sockaddr_storage *ss) {
  memset(ss, 0, sizeof *ss);
  if (a->port < 0 || a->port > 65535) return 0;
  int mapped = a->high == 0 && (a->low >> 32) == 0xffff;
  socklen_t len;
  if (as == 4) {
    if (!mapped) return 0;
    struct sockaddr_in *in = (struct sockaddr_in *)ss;
    in->sin_family = AF_INET;
    in->sin_port = htons((uint16_t)a->port);
    in->sin_addr.s_addr = htonl((uint32_t)a->low);
    len = sizeof *in;
  } else {
    struct sockaddr_in6 *in6 = (struct sockaddr_in6 *)ss;
    in6->sin6_family = AF_INET6;
    in6->sin6_port = htons((uint16_t)a->port);
    be64_to((unsigned char *)&in6->sin6_addr, a->high);
    be64_to((unsigned char *)&in6->sin6_addr + 8, a->low);
    in6->sin6_scope_id = (uint32_t)a->scope;
    len = sizeof *in6;
  }
#ifdef __APPLE__
  ((struct sockaddr *)ss)->sa_len = (uint8_t)len;
#endif
  return len;
}

// A nonblocking UDP socket bound to `host:port` (port 0 picks a free
// one); with `reuse_port`, SO_REUSEPORT is set before the bind, so other
// sockets that set it too can bind the same port (Linux spreads the
// datagrams over them by the sender's address and port; macOS delivers
// each to one of them). No SO_REUSEADDR: on Linux it would let a second
// socket of the same user bind the port and take datagrams.
static int64_t net_bind_udp(const RainStr *host, int64_t port, int reuse_port) {
  int stopped;
  struct addrinfo *a = net_resolve(host, port, 1, &stopped);
  if (!a) return stopped ? NET_CANCELLED : -2;
  int fd = socket(a->ai_family, SOCK_DGRAM, 0);
  if (fd < 0) {
    int64_t r = net_fail();
    freeaddrinfo(a);
    return r;
  }
  if (reuse_port) {
#ifdef SO_REUSEPORT
    int one = 1;
    int set = setsockopt(fd, SOL_SOCKET, SO_REUSEPORT, &one, sizeof one);
#else
    int set = -1;
    errno = ENOPROTOOPT;
#endif
    if (set < 0) {
      int64_t r = net_fail();
      close(fd);
      freeaddrinfo(a);
      return r;
    }
  }
  if (bind(fd, a->ai_addr, a->ai_addrlen) < 0) {
    int64_t r = net_fail();
    close(fd);
    freeaddrinfo(a);
    return r;
  }
  freeaddrinfo(a);
  net_nonblocking(fd);
  carry_fresh(fd);
  return fd;
}

int64_t rain_net_bind_udp(const RainStr *host, int64_t port) { return net_bind_udp(host, port, 0); }

// `Net.bind_udp_reuse_port`: `Net.bind_udp` with SO_REUSEPORT.
int64_t rain_net_bind_udp_reuse_port(const RainStr *host, int64_t port) { return net_bind_udp(host, port, 1); }

// `Net.receive_from`: the next datagram waiting on `fd`, into `buffer`'s
// room (its capacity: nothing is allocated), whose size becomes the bytes
// received, and its sender into `from`. The count, -1 when nothing is
// waiting, or a negative code (the buffer then empty). `net_status_last`
// is 1 when the datagram was longer than the room and cut short
// (MSG_TRUNC; the rest is gone), else 0.
int64_t rain_net_receive_from(int64_t fd, RainArray *buffer, RainSockAddr *from) {
  net_status_last = 0;
  if (fd < 0 || dev_dead_fd(fd)) {
    errno = EBADF;
    buffer->len = 0;
    return net_fail();
  }
  struct sockaddr_storage ss;
  memset(&ss, 0, sizeof ss);
  // No room at all: a byte of its own, so a datagram that brought any is
  // seen as cut short (macOS doesn't flag MSG_TRUNC for an empty read).
  unsigned char spare;
  int no_room = buffer->cap <= 0;
  struct iovec iov = {.iov_base = no_room ? (void *)&spare : buffer->ptr, .iov_len = no_room ? 1 : (size_t)buffer->cap};
  struct msghdr msg;
  memset(&msg, 0, sizeof msg);
  msg.msg_name = &ss;
  msg.msg_namelen = sizeof ss;
  msg.msg_iov = &iov;
  msg.msg_iovlen = 1;
  ssize_t n;
  do {
    n = recvmsg((int)fd, &msg, 0);
  } while (n < 0 && errno == EINTR);
  if (n < 0) {
    int64_t r = net_fail();
    if (r == -1) io_read_drained((int)fd);
    buffer->len = 0;
    return r;
  }
  sockaddr_to_rain(&ss, from);
  net_status_last = (msg.msg_flags & MSG_TRUNC) || (no_room && n > 0) ? 1 : 0;
  if (no_room) n = 0;
  buffer->len = (int64_t)n;
  return (int64_t)n;
}

// `Net.send_to`: the first `count` bytes of `data` as one datagram to
// `to`: the bytes sent (all of them), -1 when the socket's buffer is
// full, or a negative code (EINVAL for a count past the data). An
// address of the other family is tried in the form the socket takes (an
// IPv4 one IPv4-mapped on an IPv6 socket, a mapped one as IPv4 on an IPv4
// socket), which costs a second call only when the first was refused.
int64_t rain_net_send_to(int64_t fd, const RainArray *data, int64_t count, const RainSockAddr *to) {
  if (dev_dead_fd(fd)) fd = -1;
  if (count < 0 || count > data->len) return -(1000 + (int64_t)EINVAL);
#ifdef MSG_NOSIGNAL
  int flags = MSG_NOSIGNAL;
#else
  int flags = 0;
#endif
  struct sockaddr_storage ss;
  int as = to->family == 4 ? 4 : 6;
  socklen_t len = sockaddr_of_rain(to, as, &ss);
  if (!len) return -(1000 + (int64_t)EINVAL);
  ssize_t n;
  do {
    n = sendto((int)fd, data->ptr, (size_t)count, flags, (struct sockaddr *)&ss, len);
  } while (n < 0 && errno == EINTR);
  if (n < 0 && (errno == EAFNOSUPPORT || errno == EINVAL)) {
    int e = errno;
    len = sockaddr_of_rain(to, as == 4 ? 6 : 4, &ss);
    if (len) {
      do {
        n = sendto((int)fd, data->ptr, (size_t)count, flags, (struct sockaddr *)&ss, len);
      } while (n < 0 && errno == EINTR);
    } else {
      errno = e;
    }
  }
  if (n < 0) {
    int64_t r = net_fail();
    if (r == -1) io_write_blocked((int)fd);
    return r;
  }
  return (int64_t)n;
}

// `Net.duplicate`: another descriptor for the socket `fd` names (`dup`,
// close-on-exec), which another fiber can wait on while the first one
// waits on its own: each has its own registration with its thread's
// poller and its own claims, and the kernel gives a datagram to whichever
// receive asks first.
int64_t rain_net_duplicate(int64_t fd) {
  if (fd < 0 || fd > 0x7fffffff || dev_dead_fd(fd)) {
    errno = EBADF;
    return net_fail();
  }
  int c = fcntl((int)fd, F_DUPFD_CLOEXEC, 0);
  if (c < 0) return net_fail();
  carry_fresh(c);
  return c;
}

// ----- Unix domain sockets -----
//
// Stream sockets on a path, with the same codes as TCP's calls. The
// interpreter makes the same calls (interpreter-final:crates/interp/src/os.rs).

// `path` as a socket address; 0 if it doesn't fit (ENAMETOOLONG).
static int unix_address(const RainStr *path, struct sockaddr_un *a) {
  memset(a, 0, sizeof *a);
  a->sun_family = AF_UNIX;
  if (path->len <= 0 || path->len >= (int64_t)sizeof a->sun_path || memchr(path->ptr, 0, (size_t)path->len)) {
    errno = path->len <= 0 || path->len < (int64_t)sizeof a->sun_path ? EINVAL : ENAMETOOLONG;
    return 0;
  }
  memcpy(a->sun_path, path->ptr, (size_t)path->len);
  return 1;
}

// Whether a socket file at the address has nobody listening on it: a
// connection to it is refused.
static int unix_stale(const struct sockaddr_un *a) {
  struct stat st;
  if (lstat(a->sun_path, &st) != 0 || !S_ISSOCK(st.st_mode)) return 0;
  int fd = socket(AF_UNIX, SOCK_STREAM, 0);
  if (fd < 0) return 0;
  int r = connect(fd, (const struct sockaddr *)a, sizeof *a);
  int e = errno;
  close(fd);
  return r < 0 && e == ECONNREFUSED;
}

// A socket listening on `path`, with permissions `mode` unless it's
// negative. A socket file left by a server that's gone is replaced; one a
// server is listening on, or a file that isn't a socket, is EADDRINUSE.
//
// With a mode, the socket file has it from the moment anyone can reach
// it: it's bound inside a fresh folder only this user can enter (mkdtemp
// makes it 0700) next to `path`, given the mode there, then hard-linked to
// `path` (which fails if something is there, so a live server's file is
// never replaced) and unlinked from the folder. chmod after binding at
// `path` left a moment with the umask's mode.
static int64_t listen_unix_private(const struct sockaddr_un *a, int64_t mode) {
  char dir[sizeof a->sun_path + 16];
  const char *slash = strrchr(a->sun_path, '/');
  if (!slash) {
    snprintf(dir, sizeof dir, "./.rsXXXXXX");
  } else if (slash == a->sun_path) {
    snprintf(dir, sizeof dir, "/.rsXXXXXX");
  } else {
    snprintf(dir, sizeof dir, "%.*s/.rsXXXXXX", (int)(slash - a->sun_path), a->sun_path);
  }
  if (!mkdtemp(dir)) return net_fail();
  struct sockaddr_un t;
  memset(&t, 0, sizeof t);
  t.sun_family = AF_UNIX;
  if (strlen(dir) + 2 >= sizeof t.sun_path) {
    rmdir(dir);
    return -(1000 + ENAMETOOLONG);
  }
  snprintf(t.sun_path, sizeof t.sun_path, "%s/s", dir);
  int fd = socket(AF_UNIX, SOCK_STREAM, 0);
  if (fd < 0) {
    int64_t f = net_fail();
    rmdir(dir);
    return f;
  }
  int bound = bind(fd, (struct sockaddr *)&t, sizeof t) == 0;
  int ok = bound && chmod(t.sun_path, (mode_t)mode) == 0 && listen(fd, 128) == 0;
  int64_t f = ok ? 0 : net_fail();
  if (ok) {
    int r = link(t.sun_path, a->sun_path);
    if (r < 0 && errno == EEXIST && unix_stale(a)) {
      unlink(a->sun_path);
      r = link(t.sun_path, a->sun_path);
    }
    if (r < 0) {
      ok = 0;
      f = errno == EEXIST ? -(1000 + EADDRINUSE) : net_fail();
    }
  }
  if (bound) unlink(t.sun_path);
  rmdir(dir);
  if (!ok) {
    close(fd);
    return f;
  }
  net_nonblocking(fd);
  return fd;
}

int64_t rain_net_listen_unix(const RainStr *path, int64_t mode) {
  struct sockaddr_un a;
  if (!unix_address(path, &a)) return net_fail();
  if (mode >= 0) return listen_unix_private(&a, mode);
  int fd = socket(AF_UNIX, SOCK_STREAM, 0);
  if (fd < 0) return net_fail();
  int r = bind(fd, (struct sockaddr *)&a, sizeof a);
  if (r < 0 && errno == EADDRINUSE && unix_stale(&a)) {
    unlink(a.sun_path);
    r = bind(fd, (struct sockaddr *)&a, sizeof a);
  }
  if (r < 0 || listen(fd, 128) < 0) {
    int64_t f = net_fail();
    close(fd);
    if (r == 0) unlink(a.sun_path);
    return f;
  }
  net_nonblocking(fd);
  return fd;
}

// A socket connected to the server at `path`. Connecting to a local
// socket doesn't wait for a network, so it's made before the socket stops
// blocking.
int64_t rain_net_connect_unix(const RainStr *path) {
  struct sockaddr_un a;
  if (!unix_address(path, &a)) return net_fail();
  int fd = socket(AF_UNIX, SOCK_STREAM, 0);
  if (fd < 0) return net_fail();
  int r;
  do r = connect(fd, (struct sockaddr *)&a, sizeof a);
  while (r < 0 && errno == EINTR);
  if (r < 0) {
    int64_t f = net_fail();
    close(fd);
    // A full backlog isn't "try again later" here.
    return f == -1 ? -(1000 + EAGAIN) : f;
  }
  net_nonblocking(fd);
  net_no_sigpipe(fd);
  carry_fresh(fd);
  return fd;
}

// Two connected sockets: the first's descriptor, and the second's in
// `rain_net_status`.
int64_t rain_net_unix_pair(void) {
  int sv[2];
  if (socketpair(AF_UNIX, SOCK_STREAM, 0, sv) < 0) return net_fail();
  for (int i = 0; i < 2; i++) {
    net_nonblocking(sv[i]);
    net_no_sigpipe(sv[i]);
    carry_fresh(sv[i]);
  }
  net_status_last = sv[1];
  return sv[0];
}

// The inode of the socket file at `path`, or a negative code if there's
// none (ENOTSOCK for a file of another kind).
int64_t rain_net_socket_file_id(const RainStr *path) {
  struct sockaddr_un a;
  if (!unix_address(path, &a)) return net_fail();
  struct stat st;
  if (lstat(a.sun_path, &st) != 0) return net_fail();
  if (!S_ISSOCK(st.st_mode)) return -(1000 + ENOTSOCK);
  return (int64_t)(st.st_ino & 0x7fffffffffffffffULL);
}

// Deletes the socket file at `path` if it's still the one `id` names: 0,
// or a negative code (ENOENT when it's gone or was replaced).
int64_t rain_net_remove_socket_file(const RainStr *path, int64_t id) {
  int64_t now = rain_net_socket_file_id(path);
  if (now < 0) return now;
  if (now != id) return -(1000 + ENOENT);
  struct sockaddr_un a;
  unix_address(path, &a);
  return unlink(a.sun_path) < 0 ? net_fail() : 0;
}

#endif // RAIN_ONE_THREAD

// Whether `p` is all well-formed UTF-8, with no character cut off at the
// end: ASCII eight bytes at a time, then each sequence's continuation bytes
// against the same ranges `utf8_lossy` uses.
static int utf8_clean(const unsigned char *p, size_t n) {
  size_t i = 0;
  while (i < n) {
    while (i + 8 <= n) {
      uint64_t w;
      memcpy(&w, p + i, 8);
      if (w & 0x8080808080808080ull) break;
      i += 8;
    }
    if (i >= n) break;
    unsigned char c = p[i];
    if (c < 0x80) {
      i++;
      continue;
    }
    size_t need;
    unsigned char lo = 0x80, hi = 0xBF;
    if (c >= 0xC2 && c <= 0xDF) need = 1;
    else if (c == 0xE0) need = 2, lo = 0xA0;
    else if ((c >= 0xE1 && c <= 0xEC) || c == 0xEE || c == 0xEF) need = 2;
    else if (c == 0xED) need = 2, hi = 0x9F;
    else if (c == 0xF0) need = 3, lo = 0x90;
    else if (c >= 0xF1 && c <= 0xF3) need = 3;
    else if (c == 0xF4) need = 3, hi = 0x8F;
    else return 0;
    if (i + need >= n) return 0;
    for (size_t k = 1; k <= need; k++) {
      unsigned char d = p[i + k];
      if (d < (k == 1 ? lo : 0x80) || d > (k == 1 ? hi : 0xBF)) return 0;
    }
    i += need + 1;
  }
  return 1;
}

// Appends `p` as text, each ill-formed part replaced by U+FFFD (Unicode's
// "maximal subpart" rule, like Rust's `String::from_utf8_lossy` and the
// interpreter's `utf8_lossy`). Unless `last`, an incomplete character at
// the very end is left: returns how many bytes it used.
static size_t utf8_lossy(Buf *b, const unsigned char *p, size_t n, int last) {
  static const char bad[] = "\xEF\xBF\xBD";
  // The common case, text that's all well formed, is checked first and
  // copied in one piece (into a buffer of just its size when it's new).
  if (utf8_clean(p, n)) {
    if (b->cap == 0 && n > 0) {
      b->ptr = rain_alloc(n);
      b->cap = n;
    }
    buf_add(b, (const char *)p, n);
    return n;
  }
  size_t i = 0;
  while (i < n) {
    unsigned char c = p[i];
    if (c < 0x80) {
      size_t j = i;
      while (j < n && p[j] < 0x80) j++;
      buf_add(b, (const char *)p + i, j - i);
      i = j;
      continue;
    }
    size_t need;
    unsigned char lo = 0x80, hi = 0xBF;
    if (c >= 0xC2 && c <= 0xDF) need = 1;
    else if (c == 0xE0) need = 2, lo = 0xA0;
    else if ((c >= 0xE1 && c <= 0xEC) || c == 0xEE || c == 0xEF) need = 2;
    else if (c == 0xED) need = 2, hi = 0x9F;
    else if (c == 0xF0) need = 3, lo = 0x90;
    else if (c >= 0xF1 && c <= 0xF3) need = 3;
    else if (c == 0xF4) need = 3, hi = 0x8F;
    else {
      buf_add(b, bad, 3);
      i++;
      continue;
    }
    size_t k = 1;
    while (k <= need) {
      if (i + k >= n) {
        if (!last) return i;
        buf_add(b, bad, 3);
        return n;
      }
      unsigned char d = p[i + k];
      unsigned char l = k == 1 ? lo : 0x80, h = k == 1 ? hi : 0xBF;
      if (d < l || d > h) break;
      k++;
    }
    if (k <= need) {
      buf_add(b, bad, 3);
      i += k;
      continue;
    }
    buf_add(b, (const char *)p + i, need + 1);
    i += need + 1;
  }
  return n;
}

// ----- exit -----

// Functions that free what constants own, registered when each constant is
// initialized. They run only for the leak check: constants live until the
// program ends, and their `finalize` never runs (as in the interpreter).
typedef void (*RainExitFn)(void);
static RainExitFn *exit_fns = 0;
static size_t exit_count = 0, exit_cap = 0;

// Constants are made once, whichever thread reads one first; the lock is
// recursive, as an initializer may read other constants.
static pthread_mutex_t const_lock;
static pthread_once_t const_once = PTHREAD_ONCE_INIT;

static void const_lock_init(void) {
#if !RAIN_ONE_THREAD
  pthread_mutexattr_t a;
  pthread_mutexattr_init(&a);
  pthread_mutexattr_settype(&a, PTHREAD_MUTEX_RECURSIVE);
  pthread_mutex_init(&const_lock, &a);
#endif
}

void rain_const_lock(void) {
  pthread_once(&const_once, const_lock_init);
  pthread_mutex_lock(&const_lock);
}

void rain_const_unlock(void) { pthread_mutex_unlock(&const_lock); }

void rain_at_exit(RainExitFn f) {
  if (exit_count == exit_cap) {
    exit_cap = exit_cap ? exit_cap * 2 : 16;
    exit_fns = realloc(exit_fns, exit_cap * sizeof *exit_fns);
    if (!exit_fns) out_of_memory();
  }
  exit_fns[exit_count++] = f;
}

// ----- the program -----

// ----- files, directories, environment, clocks (`Os`) -----
//
// std/os/os.rn's operations (`rain_mir::OS_OPS`), with the same system
// calls as the interpreter (interpreter-final:crates/interp/src/sys.rs). A `String` or array
// result sets the thread's last error (`Os.error`): 0, `errno`, or -1 at
// the end of standard input. `Int64` results are negative `errno` values on
// failure.

static _Thread_local int64_t os_error_last;
static int os_argc;
static char **os_argv;

// A Rain string as a NUL-terminated copy (NULL if it holds a NUL).
static char *os_cstr(const RainStr *s) {
  if (s->len && memchr(s->ptr, 0, (size_t)s->len)) return 0;
  char *p = malloc((size_t)s->len + 1);
  if (!p) out_of_memory();
  if (s->len) memcpy(p, s->ptr, (size_t)s->len);
  p[s->len] = 0;
  return p;
}

static void os_bytes(RainArray *out, const char *p, size_t n) {
  RainArray a = {0};
  if (n) {
    rain_array_reserve(&a, 1, (int64_t)n);
    memcpy(a.ptr, p, n);
    a.len = (int64_t)n;
  }
  *out = a;
}

static void os_push_int(RainArray *a, int64_t v) {
  rain_array_reserve(a, 8, 1);
  memcpy(a->ptr + a->len * 8, &v, 8);
  a->len++;
}

#if RAIN_WINDOWS
// The calls below, on Win32 (see the `win_` functions at the top).
#define open(p, f, ...) win_open(p, f, WIN_MODE(__VA_ARGS__ __VA_OPT__(, ) 0644, 0))
#define WIN_MODE(m, ...) (unsigned)(m)
#define read(d, p, n) win_read(d, p, n)
#define write(d, p, n) win_write(d, p, n)
#define lseek(d, o, w) win_seek(d, o, w)
#define off_t int64_t
#define stat(p, st) win_stat(p, st, 1)
#define lstat(p, st) win_stat(p, st, 0)
#define fstat(d, st) win_fstat(d, st)
#define realpath(p, out) win_real_path(p)
#define access(p, m) (win_access(p, m) ? 0 : -1)
#define chdir(p) win_chdir(p)
#define ftruncate(d, n) win_truncate(d, n)
#define fsync(d) win_sync(d)
#define unlink(p) win_remove(p, 0)
#define rmdir(p) win_remove(p, 1)
#define mkdir(p, m) ((void)(m), win_mkdir(p))
#define chmod(p, m) win_chmod(p, (unsigned)(m))
#define fchmod(d, m) win_fchmod(d, (unsigned)(m))
#define rename(a, b) win_rename(a, b)
#define symlink(a, b) win_symlink(a, b)
#define link(a, b) win_link(a, b)
#endif

// Reads a whole file into `b`: 0, or errno.
static int os_read_all(const char *path, Buf *b) {
  int fd = open(path, O_RDONLY | O_CLOEXEC);
  if (fd < 0) return errno;
  char tmp[65536];
  for (;;) {
    ssize_t n = read(fd, tmp, sizeof tmp);
    if (n < 0) {
      if (errno == EINTR) continue;
      int e = errno;
      close(fd);
      buf_free(b);
      return e;
    }
    if (n == 0) break;
    buf_add(b, tmp, (size_t)n);
  }
  close(fd);
  return 0;
}

#if RAIN_TEST_WORLD
// ----- the files a test sees -----
//
// Part of "the world a test sees" (below; docs/testing.md, "The world a
// test sees"): in a
// test, `File`, `Dir` and `Path` work on files of the test's own, in memory,
// unless the test asked for the real ones (`File.use_real`, `Os.real_files`)
// or `rain test` gave it real ones from the start because it can run
// programs, call C code of its project or use Unix sockets, which can't see
// these (`RAIN_TEST_REAL_FILES`, the tests' places, comma-separated).
//
// What a test starts with: `/`, an empty `/tmp`, `/dev/null`, its working
// directory (the real one's path), empty folders at the real `TMPDIR` and
// `HOME`, and its repository's folder (`RAIN_TEST_FILES_ROOT`, one path a
// line; `files_root` in crates/driver/src/main.rs),
// whose real files and folders it can read: each is looked up on disk the
// first time the test reaches it, and from then on lives in memory, so
// writing, deleting or renaming them changes only the test's copy. Each
// real path looked up or folder listed is written to stderr as
// `\x1erain-file f PATH` or `l PATH`, once, so `rain test --cached` hashes
// them with the test's inputs (`u` stands for a path it can't name: the
// result isn't kept).
//
// Errors are the system's numbers for the same mistakes (as the owner of
// every file, without root's exemptions), descriptors are numbers from
// MEM_FD_BASE up, and times come from the test's clock. Everything is kept
// with plain malloc, apart from the program's allocator, until the test's
// process ends.
static int test_world_clock;
static int64_t test_world_clock_ns;
static int test_world_files;

#define MEM_FD_BASE ((int64_t)1 << 30)
#define MEM_DEV ((int64_t)0x7261696e) /* "rain" */

typedef struct MemNode MemNode;
struct MemNode {
  int kind; // 1 file, 2 folder, 3 symlink, 6 character device (/dev/null)
  int detached; // a folder no longer in the tree
  int64_t mode, dev, ino, nlink, atime, mtime;
  // A file's contents or a symlink's target.
  char *data;
  size_t len, cap;
  // A file or folder that stands for a real one: its path. A file's
  // contents are read when first needed (until then `len` is its size); a
  // folder's entries are looked up there by name until it's listed.
  char *lower;
  int listed;
  // A folder's entries, its parent, and the names removed from its real
  // folder.
  MemNode *parent;
  char **names;
  MemNode **kids;
  size_t nkids, capkids;
  char **gone;
  size_t ngone, capgone;
  int64_t open;
};

typedef struct MemFd {
  MemNode *node;
  int64_t pos;
  int rd, wr, app, lock, used;
} MemFd;

static pthread_mutex_t mem_lock = PTHREAD_MUTEX_INITIALIZER;
static MemNode *mem_root, *mem_cwd;
static MemNode **mem_nodes;
static size_t mem_nnodes, mem_capnodes;
static int64_t mem_next_ino = 2;
static int64_t mem_umask = 022;
static MemFd *mem_fds;
static size_t mem_nfds, mem_capfds;
// Real paths already reported, as a chained hash table.
typedef struct MemSeen {
  struct MemSeen *next;
  char text[];
} MemSeen;
static MemSeen *mem_seen[1024];

static void *mem_alloc(size_t n) {
  void *p = malloc(n ? n : 1);
  if (!p) out_of_memory();
  return p;
}

static void *mem_grow(void *p, size_t *cap, size_t need, size_t elem) {
  if (need <= *cap) return p;
  size_t c = *cap ? *cap * 2 : 8;
  while (c < need) c *= 2;
  void *q = realloc(p, c * elem);
  if (!q) out_of_memory();
  *cap = c;
  return q;
}

static char *mem_strndup(const char *s, size_t n) {
  char *p = mem_alloc(n + 1);
  memcpy(p, s, n);
  p[n] = 0;
  return p;
}

static char *mem_strdup(const char *s) { return mem_strndup(s, strlen(s)); }

// The test's clock (without moving it), or the real one.
static int64_t mem_now(void) {
  if (test_world_clock) return __atomic_load_n(&test_world_clock_ns, __ATOMIC_SEQ_CST);
  struct timespec ts;
  clock_gettime(CLOCK_REALTIME, &ts);
  return (int64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

static MemNode *mem_new(int kind, int64_t mode) {
  MemNode *n = mem_alloc(sizeof *n);
  memset(n, 0, sizeof *n);
  n->kind = kind;
  n->mode = mode & 07777;
  n->dev = MEM_DEV;
  n->ino = mem_next_ino++;
  n->nlink = 1;
  n->atime = n->mtime = mem_now();
  mem_nodes = mem_grow(mem_nodes, &mem_capnodes, mem_nnodes + 1, sizeof *mem_nodes);
  mem_nodes[mem_nnodes++] = n;
  return n;
}

// Writes `\x1erain-file KIND PATH` to stderr the first time.
static void mem_report(char kind, const char *path) {
  uint64_t h = 1469598103934665603ULL ^ (unsigned char)kind;
  for (const char *p = path; *p; p++) h = (h ^ (unsigned char)*p) * 1099511628211ULL;
  size_t n = strlen(path);
  MemSeen **slot = &mem_seen[h % 1024];
  for (MemSeen *s = *slot; s; s = s->next)
    if (s->text[0] == kind && strcmp(s->text + 1, path) == 0) return;
  MemSeen *s = mem_alloc(sizeof *s + n + 2);
  s->text[0] = kind;
  memcpy(s->text + 1, path, n + 1);
  s->next = *slot;
  *slot = s;
  Buf b = {0};
  buf_cstr(&b, "\x1erain-file ");
  if (strchr(path, '\n')) {
    buf_cstr(&b, "u -");
  } else {
    buf_add(&b, &kind, 1);
    buf_cstr(&b, " ");
    buf_cstr(&b, path);
  }
  buf_cstr(&b, "\n");
  write_all(2, b.ptr, b.len);
  buf_free(&b);
}

static char *mem_join(const char *dir, const char *name) {
  size_t a = strlen(dir), b = strlen(name);
  int slash = a > 0 && dir[a - 1] == '/';
  char *p = mem_alloc(a + b + 2);
  memcpy(p, dir, a);
  if (!slash) p[a++] = '/';
  memcpy(p + a, name, b + 1);
  return p;
}

// A node for the real file at `path` (lstat'd as `st`).
static MemNode *mem_from_real(const char *path, const struct stat *st) {
  int kind = S_ISDIR(st->st_mode) ? 2 : S_ISLNK(st->st_mode) ? 3 : 1;
  MemNode *n = mem_new(kind, st->st_mode);
  n->dev = (int64_t)st->st_dev;
  n->ino = (int64_t)st->st_ino;
#ifdef __APPLE__
  n->mtime = (int64_t)st->st_mtimespec.tv_sec * 1000000000 + st->st_mtimespec.tv_nsec;
  n->atime = (int64_t)st->st_atimespec.tv_sec * 1000000000 + st->st_atimespec.tv_nsec;
#else
  n->mtime = (int64_t)st->st_mtim.tv_sec * 1000000000 + st->st_mtim.tv_nsec;
  n->atime = (int64_t)st->st_atim.tv_sec * 1000000000 + st->st_atim.tv_nsec;
#endif
  if (kind == 3) {
    char buf[4096];
    ssize_t k = readlink(path, buf, sizeof buf);
    if (k < 0) k = 0;
    n->data = mem_strndup(buf, (size_t)k);
    n->len = n->cap = (size_t)k;
  } else {
    n->lower = mem_strdup(path);
    if (kind == 1) n->len = (size_t)st->st_size;
  }
  return n;
}

static void mem_add(MemNode *dir, const char *name, MemNode *node) {
  if (dir->nkids == dir->capkids) {
    size_t c = dir->capkids ? dir->capkids * 2 : 8;
    char **names = realloc(dir->names, c * sizeof *names);
    if (!names) out_of_memory();
    dir->names = names;
    MemNode **kids = realloc(dir->kids, c * sizeof *kids);
    if (!kids) out_of_memory();
    dir->kids = kids;
    dir->capkids = c;
  }
  dir->names[dir->nkids] = mem_strdup(name);
  dir->kids[dir->nkids] = node;
  dir->nkids++;
  dir->mtime = mem_now();
  if (node->kind == 2) {
    node->parent = dir;
    node->detached = 0;
  }
}

static int mem_was_gone(MemNode *dir, const char *name) {
  for (size_t i = 0; i < dir->ngone; i++)
    if (strcmp(dir->gone[i], name) == 0) return 1;
  return 0;
}

// Takes entry `name` out of `dir`; a real one stays gone.
static MemNode *mem_unlink(MemNode *dir, const char *name) {
  for (size_t i = 0; i < dir->nkids; i++) {
    if (strcmp(dir->names[i], name) != 0) continue;
    MemNode *n = dir->kids[i];
    free(dir->names[i]);
    memmove(dir->names + i, dir->names + i + 1, (dir->nkids - i - 1) * sizeof *dir->names);
    memmove(dir->kids + i, dir->kids + i + 1, (dir->nkids - i - 1) * sizeof *dir->kids);
    dir->nkids--;
    if (dir->lower && !dir->listed && !mem_was_gone(dir, name)) {
      dir->gone = mem_grow(dir->gone, &dir->capgone, dir->ngone + 1, sizeof *dir->gone);
      dir->gone[dir->ngone++] = mem_strdup(name);
    }
    dir->mtime = mem_now();
    return n;
  }
  return 0;
}

// A file's last name is gone and nothing has it open: its contents go.
static void mem_maybe_free(MemNode *n) {
  if (n->kind == 1 && n->nlink <= 0 && n->open <= 0) {
    free(n->data);
    n->data = 0;
    n->len = n->cap = 0;
    free(n->lower);
    n->lower = 0;
  }
}

// Entry `name` of folder `dir`, looking it up on disk if `dir` stands for a
// real folder that hasn't been listed.
static MemNode *mem_child(MemNode *dir, const char *name) {
  for (size_t i = 0; i < dir->nkids; i++)
    if (strcmp(dir->names[i], name) == 0) return dir->kids[i];
  if (!dir->lower || dir->listed || mem_was_gone(dir, name)) return 0;
  char *path = mem_join(dir->lower, name);
  mem_report('f', path);
  struct stat st;
  MemNode *n = 0;
  if (lstat(path, &st) == 0) {
    n = mem_from_real(path, &st);
    int64_t keep = dir->mtime;
    mem_add(dir, name, n);
    dir->mtime = keep;
  }
  free(path);
  return n;
}

// Brings every real entry of `dir` in, once.
static int mem_list_real(MemNode *dir) {
  if (!dir->lower || dir->listed) return 0;
  mem_report('l', dir->lower);
  DIR *d = opendir(dir->lower);
  if (!d) return errno;
  struct dirent *e;
  while ((e = readdir(d))) {
    if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
    (void)mem_child(dir, e->d_name);
  }
  closedir(d);
  dir->listed = 1;
  return 0;
}

// A real file's contents, read the first time they're needed.
static int mem_load(MemNode *n) {
  if (n->kind != 1 || !n->lower) return 0;
  mem_report('f', n->lower);
  Buf b = {0};
  int e = os_read_all(n->lower, &b);
  if (e) return e;
  free(n->data);
  n->data = mem_alloc(b.len);
  if (b.len) memcpy(n->data, b.ptr, b.len);
  n->len = n->cap = b.len;
  buf_free(&b);
  free(n->lower);
  n->lower = 0;
  return 0;
}

typedef struct {
  char **v;
  size_t n, cap;
} MemParts;

static void mem_split(MemParts *q, const char *s) {
  while (*s) {
    while (*s == '/') s++;
    const char *e = s;
    while (*e && *e != '/') e++;
    if (e > s) {
      q->v = mem_grow(q->v, &q->cap, q->n + 1, sizeof *q->v);
      q->v[q->n++] = mem_strndup(s, (size_t)(e - s));
    }
    s = e;
  }
}

static void mem_parts_free(MemParts *q) {
  for (size_t i = 0; i < q->n; i++) free(q->v[i]);
  free(q->v);
}

// Where `path` leads: the folder holding its last part (`*dir`, or 0 for
// `/`, `.` and `..`, whose node is `*node`), that part's name (`*name`,
// malloc'd) and its node, or 0 if it doesn't exist. A final symlink is
// followed if `follow` (or the path ends in `/`). 0, or the error number.
static int mem_resolve(const char *path, int follow, MemNode **dir, char **name, MemNode **node) {
  *dir = 0;
  *name = 0;
  *node = 0;
  if (!*path) return ENOENT;
  size_t plen = strlen(path);
  if (plen >= 4096) return ENAMETOOLONG;
  int trailing = path[plen - 1] == '/';
  MemNode *cur = path[0] == '/' ? mem_root : mem_cwd;
  if (!cur || cur->detached) return ENOENT;
  MemParts q = {0};
  mem_split(&q, path);
  int links = 0, err = 0;
  size_t i = 0;
  if (q.n == 0) *node = cur;
  while (i < q.n) {
    const char *c = q.v[i];
    int last = i + 1 == q.n;
    if (cur->kind != 2) {
      err = ENOTDIR;
      break;
    }
    if (!(cur->mode & 0100)) {
      err = EACCES;
      break;
    }
    MemNode *next;
    if (!strcmp(c, ".")) next = cur;
    else if (!strcmp(c, "..")) next = cur->parent ? cur->parent : cur;
    else next = mem_child(cur, c);
    int dot = !strcmp(c, ".") || !strcmp(c, "..");
    if (next && next->kind == 3 && (!last || follow || trailing)) {
      if (++links > 40) {
        err = ELOOP;
        break;
      }
      MemParts t = {0};
      mem_split(&t, next->data);
      if (next->len == 0) {
        mem_parts_free(&t);
        err = ENOENT;
        break;
      }
      if (next->data[0] == '/') cur = mem_root;
      for (size_t j = i + 1; j < q.n; j++) {
        t.v = mem_grow(t.v, &t.cap, t.n + 1, sizeof *t.v);
        t.v[t.n++] = q.v[j];
        q.v[j] = 0;
      }
      for (size_t j = 0; j <= i; j++) free(q.v[j]);
      free(q.v);
      q = t;
      i = 0;
      if (q.n == 0) {
        *node = cur;
        *dir = 0;
        break;
      }
      continue;
    }
    if (last) {
      if (dot) {
        *node = next;
      } else {
        *dir = cur;
        *name = mem_strdup(c);
        *node = next;
      }
      if (trailing && next && next->kind != 2) err = ENOTDIR;
      break;
    }
    if (!next) {
      err = ENOENT;
      break;
    }
    cur = next;
    i++;
  }
  mem_parts_free(&q);
  if (err) {
    free(*name);
    *name = 0;
    *dir = 0;
    *node = 0;
  }
  return err;
}

// A folder's path, from its parents.
static void mem_dir_path(MemNode *d, Buf *out) {
  if (!d->parent || d == mem_root) {
    buf_cstr(out, "/");
    return;
  }
  const char *name = "";
  for (size_t i = 0; i < d->parent->nkids; i++)
    if (d->parent->kids[i] == d) name = d->parent->names[i];
  mem_dir_path(d->parent, out);
  if (out->len > 1) buf_cstr(out, "/");
  buf_cstr(out, name);
}

static int mem_can(MemNode *n, int64_t bits) { return (n->mode & bits) == bits; }

// Makes each folder of absolute `path` that's missing, through real ones;
// the last.
static MemNode *mem_mkdir_p(const char *path, int64_t mode) {
  MemParts q = {0};
  mem_split(&q, path);
  MemNode *cur = mem_root;
  for (size_t i = 0; i < q.n && cur; i++) {
    if (!strcmp(q.v[i], ".") || !strcmp(q.v[i], "..")) continue;
    MemNode *n = mem_child(cur, q.v[i]);
    if (!n) {
      n = mem_new(2, mode);
      mem_add(cur, q.v[i], n);
    }
    cur = n->kind == 2 ? n : 0;
  }
  mem_parts_free(&q);
  return cur;
}

// Sets up the test's files (with the lock held or before threads start).
static void mem_start(void) {
  mode_t m = umask(022);
  umask(m);
  mem_umask = (int64_t)m;
  mem_root = mem_new(2, 0755);
  const char *roots = getenv("RAIN_TEST_FILES_ROOT");
  if (roots) {
    char *all = mem_strdup(roots);
    // The canonical path first, then other spellings of it, each line.
    char *first = 0;
    for (char *line = strtok(all, "\n"); line; line = strtok(0, "\n")) {
      if (line[0] != '/') continue;
      char *slash = strrchr(line, '/');
      char *parent = mem_strndup(line, slash == line ? 1 : (size_t)(slash - line));
      MemNode *p = mem_mkdir_p(parent, 0755);
      free(parent);
      if (!p || !slash[1] || mem_child(p, slash + 1)) continue;
      if (!first) {
        struct stat st;
        if (stat(line, &st) != 0 || !S_ISDIR(st.st_mode)) continue;
        MemNode *r = mem_from_real(line, &st);
        mem_add(p, slash + 1, r);
        first = line;
      } else {
        MemNode *l = mem_new(3, 0777);
        l->data = mem_strdup(first);
        l->len = l->cap = strlen(first);
        mem_add(p, slash + 1, l);
      }
    }
    free(all);
  }
  MemNode *tmp = mem_mkdir_p("/tmp", 0755);
  if (tmp) tmp->mode = 01777;
  MemNode *dev = mem_mkdir_p("/dev", 0755);
  if (dev && !mem_child(dev, "null")) mem_add(dev, "null", mem_new(6, 0666));
  const char *t = getenv("TMPDIR");
  if (t && t[0] == '/') mem_mkdir_p(t, 0700);
  const char *h = getenv("HOME");
  if (h && h[0] == '/') mem_mkdir_p(h, 0755);
  char buf[4096];
  mem_cwd = getcwd(buf, sizeof buf) ? mem_mkdir_p(buf, 0755) : mem_root;
  if (!mem_cwd) mem_cwd = mem_root;
}

static int64_t mem_open_node(MemNode *n, int rd, int wr, int app) {
  size_t i = 0;
  while (i < mem_nfds && mem_fds[i].used) i++;
  if (i == mem_nfds) {
    mem_fds = mem_grow(mem_fds, &mem_capfds, mem_nfds + 1, sizeof *mem_fds);
    mem_nfds++;
  }
  MemFd f = {n, 0, rd, wr, app, 0, 1};
  mem_fds[i] = f;
  n->open++;
  return MEM_FD_BASE + (int64_t)i;
}

static MemFd *mem_fd(int64_t fd) {
  if (fd < MEM_FD_BASE) return 0;
  size_t i = (size_t)(fd - MEM_FD_BASE);
  return i < mem_nfds && mem_fds[i].used ? &mem_fds[i] : 0;
}

// `open`: a descriptor, or a negative error number. Flags as
// `rain_os_open_write`'s.
static int64_t mem_open(const char *path, int rd, int wr, int app, int creat, int trunc, int excl,
                        int64_t perm) {
  MemNode *dir, *n;
  char *name;
  int e = mem_resolve(path, !(creat && excl), &dir, &name, &n);
  if (e) return -e;
  if (!n) {
    if (!creat) e = ENOENT;
    else if (!dir) e = EEXIST;
    else if (!mem_can(dir, 0300)) e = EACCES;
    else {
      n = mem_new(1, perm & ~mem_umask);
      mem_add(dir, name, n);
    }
  } else if (creat && excl) {
    e = EEXIST;
  } else if (n->kind == 2 && wr) {
    e = EISDIR;
  } else if ((rd && !mem_can(n, 0400)) || (wr && !mem_can(n, 0200))) {
    e = EACCES;
  } else if (n->kind == 1 && wr) {
    if (trunc) {
      free(n->lower);
      n->lower = 0;
      n->len = 0;
      n->mtime = mem_now();
    } else {
      e = mem_load(n);
    }
  }
  free(name);
  if (e) return -e;
  return mem_open_node(n, rd, wr, app);
}

static int64_t mem_fd_write(MemFd *f, const char *s, size_t k) {
  if (!f->wr) return -EBADF;
  MemNode *n = f->node;
  if (n->kind == 6) return (int64_t)k;
  if (n->kind != 1) return -EISDIR;
  int e = mem_load(n);
  if (e) return -e;
  if (f->app) f->pos = (int64_t)n->len;
  size_t end = (size_t)f->pos + k;
  if (end > n->cap) {
    size_t c = n->cap ? n->cap : 64;
    while (c < end) c *= 2;
    char *d = realloc(n->data, c);
    if (!d) out_of_memory();
    n->data = d;
    n->cap = c;
  }
  if ((size_t)f->pos > n->len) memset(n->data + n->len, 0, (size_t)f->pos - n->len);
  if (k) memcpy(n->data + f->pos, s, k);
  if (end > n->len) n->len = end;
  f->pos = (int64_t)end;
  n->mtime = mem_now();
  return (int64_t)k;
}

static int64_t mem_write_path(const char *path, const char *s, size_t k, int append) {
  int64_t fd = mem_open(path, 0, 1, append, 1, !append, 0, 0644);
  if (fd < 0) return fd;
  MemFd *f = mem_fd(fd);
  int64_t r = mem_fd_write(f, s, k);
  f->used = 0;
  f->node->open--;
  return r < 0 ? r : 0;
}

static void mem_fd_close_locked(MemFd *f) {
  f->used = 0;
  f->node->open--;
  mem_maybe_free(f->node);
}

// The C side of `File.use_real`: the real files from now on. Files the
// test made stay in memory, and open ones keep working.
static void mem_use_real(void) { test_world_files = 0; }

// Reading the contents of a file in memory: 0, or the error number.
static int mem_read_path(const char *path, Buf *b) {
  MemNode *dir, *n;
  char *name;
  int e = mem_resolve(path, 1, &dir, &name, &n);
  free(name);
  if (!e && !n) e = ENOENT;
  if (!e && n->kind == 2) e = EISDIR;
  if (!e && !mem_can(n, 0400)) e = EACCES;
  if (!e) e = mem_load(n);
  if (!e && n->kind == 1) buf_add(b, n->data ? n->data : "", n->len);
  return e;
}

// A program a test runs can't see the test's files.
__attribute__((noreturn)) void rain_fail_panic(int64_t depth, const RainStr *message);
static void mem_refuse(const char *what) {
  Buf b = {0};
  buf_cstr(&b, "a test can't ");
  buf_cstr(&b, what);
  buf_cstr(&b, " while it uses its in-memory files (they're only in the test's process): call "
               "`File.use_real` first (docs/testing.md, \"The world a test sees\")");
  RainStr s = {b.ptr, (int64_t)b.len, (int64_t)b.cap};
  rain_fail_panic(0, &s);
}
#endif

#if RAIN_TEST_WORLD
// ----- `Os` calls on the test's files (each takes `mem_lock`) -----
static void os_lossy(RainStr *out, const char *s, size_t n);
static int os_name_cmp(const void *x, const void *y);

#define MEM_LOCK() pthread_mutex_lock(&mem_lock)
#define MEM_UNLOCK() pthread_mutex_unlock(&mem_lock)

static void mem_push_time(RainArray *a, int64_t ns) {
  int64_t s = ns / 1000000000, r = ns % 1000000000;
  if (r < 0) r += 1000000000, s -= 1;
  os_push_int(a, s);
  os_push_int(a, r);
}

static void mem_push_info(RainArray *a, const MemNode *n) {
  os_push_int(a, n->kind);
  os_push_int(a, n->kind == 1 || n->kind == 3 ? (int64_t)n->len : 0);
  mem_push_time(a, n->mtime);
  os_push_int(a, n->mode & 07777);
  os_push_int(a, n->dev);
  os_push_int(a, n->ino);
}

static void mem_file_info(RainArray *out, const char *p, int follow) {
  RainArray a = {0};
  MEM_LOCK();
  MemNode *dir, *n;
  char *name;
  int e = mem_resolve(p, follow, &dir, &name, &n);
  free(name);
  if (!e && !n) e = ENOENT;
  os_error_last = e;
  if (!e) {
    if (n->kind == 1 && n->lower) mem_report('f', n->lower);
    mem_push_info(&a, n);
  }
  MEM_UNLOCK();
  *out = a;
}

static void mem_list_dir(RainArray *out, const char *p) {
  RainArray a = {0};
  MEM_LOCK();
  MemNode *dir, *n;
  char *name;
  int e = mem_resolve(p, 1, &dir, &name, &n);
  free(name);
  if (!e && !n) e = ENOENT;
  if (!e && n->kind != 2) e = ENOTDIR;
  if (!e && !mem_can(n, 0400)) e = EACCES;
  if (!e) e = mem_list_real(n);
  if (!e) {
    for (size_t i = 0; i < n->nkids; i++) {
      Buf t = {0};
      utf8_lossy(&t, (const unsigned char *)n->names[i], strlen(n->names[i]), 1);
      rain_array_reserve(&a, (int64_t)sizeof(RainStr), 1);
      buf_into(&t, (RainStr *)(a.ptr + a.len * (int64_t)sizeof(RainStr)));
      a.len++;
    }
  }
  MEM_UNLOCK();
  if (a.len > 1) qsort(a.ptr, (size_t)a.len, sizeof(RainStr), os_name_cmp);
  os_error_last = e;
  *out = a;
}

static void mem_real_path(RainStr *out, const char *p) {
  MEM_LOCK();
  MemNode *dir, *n;
  char *name;
  int e = mem_resolve(p, 1, &dir, &name, &n);
  if (!e && !n) e = ENOENT;
  Buf b = {0};
  if (!e) {
    mem_dir_path(n->kind == 2 || !dir ? n : dir, &b);
    if (n->kind != 2 && dir) {
      if (b.len > 1) buf_cstr(&b, "/");
      buf_cstr(&b, name);
    }
  }
  free(name);
  MEM_UNLOCK();
  os_error_last = e;
  out->ptr = 0;
  out->len = out->cap = 0;
  if (!e) os_lossy(out, b.ptr, b.len);
  buf_free(&b);
}

static void mem_read_link(RainStr *out, const char *p) {
  MEM_LOCK();
  MemNode *dir, *n;
  char *name;
  int e = mem_resolve(p, 0, &dir, &name, &n);
  free(name);
  if (!e && !n) e = ENOENT;
  if (!e && n->kind != 3) e = EINVAL;
  out->ptr = 0;
  out->len = out->cap = 0;
  if (!e) os_lossy(out, n->data, n->len);
  MEM_UNLOCK();
  os_error_last = e;
}

static int32_t mem_access(const char *p, int64_t mode) {
  MEM_LOCK();
  MemNode *dir, *n;
  char *name;
  int e = mem_resolve(p, 1, &dir, &name, &n);
  free(name);
  int r = !e && n;
  if (r && mode == 1) r = mem_can(n, 0400);
  if (r && mode == 2) r = mem_can(n, 0200);
  if (r && mode == 4) r = mem_can(n, 0100);
  MEM_UNLOCK();
  return r;
}

static void mem_get_cwd(RainStr *out) {
  MEM_LOCK();
  out->ptr = 0;
  out->len = out->cap = 0;
  if (!mem_cwd || mem_cwd->detached) {
    os_error_last = ENOENT;
  } else {
    Buf b = {0};
    mem_dir_path(mem_cwd, &b);
    os_lossy(out, b.ptr, b.len);
    buf_free(&b);
    os_error_last = 0;
  }
  MEM_UNLOCK();
}

static int64_t mem_chdir(const char *p) {
  MEM_LOCK();
  MemNode *dir, *n;
  char *name;
  int e = mem_resolve(p, 1, &dir, &name, &n);
  free(name);
  if (!e && !n) e = ENOENT;
  if (!e && n->kind != 2) e = ENOTDIR;
  if (!e && !mem_can(n, 0100)) e = EACCES;
  if (!e) mem_cwd = n;
  MEM_UNLOCK();
  return -(int64_t)e;
}

static int64_t mem_open_locked(const char *path, int rd, int wr, int app, int creat, int trunc,
                               int excl, int64_t perm) {
  MEM_LOCK();
  int64_t r = mem_open(path, rd, wr, app, creat, trunc, excl, perm);
  MEM_UNLOCK();
  return r;
}

static int64_t mem_write_locked(const char *path, const char *s, size_t k, int append) {
  MEM_LOCK();
  int64_t r = mem_write_path(path, s, k, append);
  MEM_UNLOCK();
  return r;
}

// Unlinks a file, symlink or (for `remove_tree`) anything: 0 or errno.
static int mem_drop_entry(MemNode *dir, const char *name, MemNode *n) {
  if (!mem_can(dir, 0300)) return EACCES;
  (void)mem_unlink(dir, name);
  if (n->kind == 2) {
    n->detached = 1;
  } else {
    n->nlink--;
    mem_maybe_free(n);
  }
  return 0;
}

static int64_t mem_delete(const char *p) {
  MEM_LOCK();
  MemNode *dir, *n;
  char *name;
  int e = mem_resolve(p, 0, &dir, &name, &n);
  if (!e && !n) e = ENOENT;
#ifdef __linux__
  if (!e && n->kind == 2) e = EISDIR;
#else
  if (!e && n->kind == 2) e = EPERM;
#endif
  if (!e && !dir) e = EBUSY;
  if (!e) e = mem_drop_entry(dir, name, n);
  free(name);
  MEM_UNLOCK();
  return -(int64_t)e;
}

static int64_t mem_rmdir(const char *p) {
  MEM_LOCK();
  MemNode *dir, *n;
  char *name;
  int e = mem_resolve(p, 0, &dir, &name, &n);
  if (!e && !n) e = ENOENT;
  if (!e && n->kind != 2) e = ENOTDIR;
  if (!e && !dir) e = n == mem_root ? EBUSY : EINVAL;
  if (!e) e = mem_list_real(n);
  if (!e && n->nkids) e = ENOTEMPTY;
  if (!e) e = mem_drop_entry(dir, name, n);
  free(name);
  MEM_UNLOCK();
  return -(int64_t)e;
}

static int mem_remove_tree_at(MemNode *dir, const char *name, MemNode *n) {
  if (n->kind == 2) {
    if (!mem_can(n, 0700)) return EACCES;
    int e = mem_list_real(n);
    if (e) return e;
    while (n->nkids) {
      char *kid = mem_strdup(n->names[n->nkids - 1]);
      e = mem_remove_tree_at(n, kid, n->kids[n->nkids - 1]);
      free(kid);
      if (e) return e;
    }
  }
  return mem_drop_entry(dir, name, n);
}

static int64_t mem_remove_tree(const char *p) {
  MEM_LOCK();
  MemNode *dir, *n;
  char *name;
  int e = mem_resolve(p, 0, &dir, &name, &n);
  if (!e && !n) e = ENOENT;
  if (!e && !dir) e = n == mem_root ? EBUSY : EINVAL;
  if (!e) e = mem_remove_tree_at(dir, name, n);
  free(name);
  MEM_UNLOCK();
  return -(int64_t)e;
}

static int64_t mem_mkdir(const char *p, int64_t mode) {
  MEM_LOCK();
  MemNode *dir, *n;
  char *name;
  int e = mem_resolve(p, 0, &dir, &name, &n);
  if (!e && (n || !dir)) e = EEXIST;
  if (!e && !mem_can(dir, 0300)) e = EACCES;
  if (!e) mem_add(dir, name, mem_new(2, mode & ~mem_umask));
  free(name);
  MEM_UNLOCK();
  return -(int64_t)e;
}

static int64_t mem_chmod(const char *p, int64_t mode) {
  MEM_LOCK();
  MemNode *dir, *n;
  char *name;
  int e = mem_resolve(p, 1, &dir, &name, &n);
  free(name);
  if (!e && !n) e = ENOENT;
  if (!e) n->mode = mode & 07777;
  MEM_UNLOCK();
  return -(int64_t)e;
}

static int64_t mem_rename(const char *from, const char *to) {
  MEM_LOCK();
  MemNode *fd, *fnode, *td, *tnode;
  char *fname, *tname = 0;
  int e = mem_resolve(from, 0, &fd, &fname, &fnode);
  if (!e && !fnode) e = ENOENT;
  if (!e && !fd) e = fnode == mem_root ? EBUSY : EINVAL;
  if (!e) e = mem_resolve(to, 0, &td, &tname, &tnode);
  if (!e && !td) e = tnode == mem_root ? EBUSY : EINVAL;
  if (!e && tnode == fnode) goto done;
  if (!e && fnode->kind == 2) {
    if (tnode && tnode->kind != 2) e = ENOTDIR;
    if (!e && tnode) e = mem_list_real(tnode);
    if (!e && tnode && tnode->nkids) e = ENOTEMPTY;
    for (MemNode *d = td; !e && d; d = d->parent)
      if (d == fnode) e = EINVAL;
  } else if (!e && tnode && tnode->kind == 2) {
    e = EISDIR;
  }
  if (!e && (!mem_can(fd, 0300) || !mem_can(td, 0300))) e = EACCES;
  if (!e) {
    if (tnode) (void)mem_drop_entry(td, tname, tnode);
    (void)mem_unlink(fd, fname);
    mem_add(td, tname, fnode);
  }
done:
  free(fname);
  free(tname);
  MEM_UNLOCK();
  return -(int64_t)e;
}

static int64_t mem_symlink(const char *target, const char *link) {
  MEM_LOCK();
  MemNode *dir, *n;
  char *name;
  int e = mem_resolve(link, 0, &dir, &name, &n);
  if (!e && (n || !dir)) e = EEXIST;
  if (!e && !mem_can(dir, 0300)) e = EACCES;
  if (!e) {
#ifdef __APPLE__
    MemNode *l = mem_new(3, 0777 & ~mem_umask);
#else
    MemNode *l = mem_new(3, 0777);
#endif
    l->data = mem_strdup(target);
    l->len = l->cap = strlen(target);
    mem_add(dir, name, l);
  }
  free(name);
  MEM_UNLOCK();
  return -(int64_t)e;
}

static int64_t mem_set_times(const char *p, int64_t atime, int64_t mtime, int follow) {
  MEM_LOCK();
  MemNode *dir, *n;
  char *name;
  int e = mem_resolve(p, follow, &dir, &name, &n);
  free(name);
  if (!e && !n) e = ENOENT;
  if (!e) {
    n->atime = atime;
    n->mtime = mtime;
  }
  MEM_UNLOCK();
  return -(int64_t)e;
}

static int64_t mem_link(const char *target, const char *link) {
  MEM_LOCK();
  MemNode *tdir, *t, *dir, *n;
  char *tname, *name = 0;
#ifdef __linux__
  int e = mem_resolve(target, 0, &tdir, &tname, &t);
#else
  int e = mem_resolve(target, 1, &tdir, &tname, &t);
#endif
  if (!e && !t) e = ENOENT;
  if (!e && t->kind == 2) e = EPERM;
  if (!e) e = mem_resolve(link, 0, &dir, &name, &n);
  if (!e && (n || !dir)) e = EEXIST;
  if (!e && !mem_can(dir, 0300)) e = EACCES;
  if (!e) {
    t->nlink++;
    mem_add(dir, name, t);
  }
  free(tname);
  free(name);
  MEM_UNLOCK();
  return -(int64_t)e;
}

static void mem_fd_read(RainArray *out, int64_t fd, int64_t max) {
  MEM_LOCK();
  MemFd *f = mem_fd(fd);
  int e = !f ? EBADF : !f->rd ? EBADF : f->node->kind == 2 ? EISDIR : 0;
  if (!e && f->node->kind == 1) e = mem_load(f->node);
  size_t n = 0;
  const char *from = "";
  if (!e && f->node->kind == 1 && f->pos < (int64_t)f->node->len) {
    n = f->node->len - (size_t)f->pos;
    if (max >= 0 && n > (size_t)max) n = (size_t)max;
    from = f->node->data + f->pos;
    f->pos += (int64_t)n;
  }
  os_error_last = e;
  os_bytes(out, from, n);
  MEM_UNLOCK();
}

static int64_t mem_fd_seek(int64_t fd, int64_t off, int64_t whence) {
  MEM_LOCK();
  MemFd *f = mem_fd(fd);
  int64_t r;
  if (!f) {
    r = -EBADF;
  } else {
    int64_t base = whence == 1 ? f->pos : whence == 2 ? (int64_t)f->node->len : 0;
    r = base + off;
    if (r < 0) r = -EINVAL;
    else f->pos = r;
  }
  MEM_UNLOCK();
  return r;
}

static int64_t mem_fd_close(int64_t fd) {
  MEM_LOCK();
  MemFd *f = mem_fd(fd);
  if (f) mem_fd_close_locked(f);
  MEM_UNLOCK();
  return f ? 0 : -EBADF;
}

static int64_t mem_fd_write_locked(int64_t fd, const char *s, size_t k) {
  MEM_LOCK();
  MemFd *f = mem_fd(fd);
  int64_t r = f ? mem_fd_write(f, s, k) : -EBADF;
  MEM_UNLOCK();
  return r;
}

static void mem_fd_info(RainArray *out, int64_t fd) {
  RainArray a = {0};
  MEM_LOCK();
  MemFd *f = mem_fd(fd);
  int e = !f ? EBADF : 0;
  // A file on disk that was only opened so far has its size there.
  if (!e && f->node->kind == 1) e = mem_load(f->node);
  if (!e) mem_push_info(&a, f->node);
  os_error_last = e;
  MEM_UNLOCK();
  *out = a;
}

static int64_t mem_fd_chmod(int64_t fd, int64_t mode) {
  MEM_LOCK();
  MemFd *f = mem_fd(fd);
  if (f) f->node->mode = mode & 07777;
  MEM_UNLOCK();
  return f ? 0 : -EBADF;
}

static int64_t mem_fd_truncate(int64_t fd, int64_t size) {
  MEM_LOCK();
  MemFd *f = mem_fd(fd);
  int e = !f ? EBADF : !f->wr || f->node->kind != 1 ? EINVAL : size < 0 ? EINVAL : 0;
  if (!e) e = mem_load(f->node);
  if (!e) {
    MemNode *n = f->node;
    if ((size_t)size > n->cap) {
      char *d = realloc(n->data, (size_t)size);
      if (!d) out_of_memory();
      n->data = d;
      n->cap = (size_t)size;
    }
    if ((size_t)size > n->len) memset(n->data + n->len, 0, (size_t)size - n->len);
    n->len = (size_t)size;
    n->mtime = mem_now();
  }
  MEM_UNLOCK();
  return -(int64_t)e;
}

static int64_t mem_fd_sync(int64_t fd) {
  MEM_LOCK();
  int ok = mem_fd(fd) != 0;
  MEM_UNLOCK();
  return ok ? 0 : -EBADF;
}

// `flock` without waiting: 0, 1 when another descriptor's lock is in the
// way, or -errno.
static int64_t mem_fd_flock(int64_t fd, int64_t op) {
  MEM_LOCK();
  MemFd *f = mem_fd(fd);
  int64_t r = 0;
  if (!f) {
    r = -EBADF;
  } else if (op == 1 || op == 2) {
    for (size_t i = 0; i < mem_nfds; i++) {
      MemFd *g = &mem_fds[i];
      if (g == f || !g->used || g->node != f->node || !g->lock) continue;
      if (op == 2 || g->lock == 2) r = 1;
    }
    if (!r) f->lock = (int)op;
  } else {
    f->lock = 0;
  }
  MEM_UNLOCK();
  return r;
}
#endif

static int os_read_path(const RainStr *path, Buf *b) {
  char *p = os_cstr(path);
  if (!p) return EINVAL;
#if RAIN_TEST_WORLD
  if (test_world_files) {
    MEM_LOCK();
    int e = mem_read_path(p, b);
    MEM_UNLOCK();
    free(p);
    return e;
  }
#endif
  int e = os_read_all(p, b);
  free(p);
  return e;
}

void rain_os_read_file(RainStr *out, const RainStr *path) {
  Buf b = {0};
  int e = os_read_path(path, &b);
  os_error_last = e;
  Buf t = {0};
  if (!e) utf8_lossy(&t, (const unsigned char *)b.ptr, b.len, 1);
  buf_free(&b);
  buf_into(&t, out);
}

void rain_os_read_bytes(RainArray *out, const RainStr *path) {
  Buf b = {0};
  int e = os_read_path(path, &b);
  os_error_last = e;
  os_bytes(out, b.ptr, e ? 0 : b.len);
  buf_free(&b);
}

// Files `embed` put into the program (SPEC §11), sorted by id. Codegen
// defines the real table in programs that embed files; these weak ones
// stand in otherwise. Release builds point `data` at the contents; dev
// builds set `disk` instead, and the file is read as it is now. They aren't
// `const`: gcc would use the stand-ins' values here, whatever is linked.
typedef struct RainEmbed {
  const char *id;
  int64_t id_len;
  const char *data;
  int64_t len;
  const char *disk;
} RainEmbed;
__attribute__((weak)) RainEmbed rain_embed_table[1] = {{0, 0, 0, 0, 0}};
__attribute__((weak)) int64_t rain_embed_count = 0;

void rain_os_embed_read(RainArray *out, const RainStr *id) {
  int64_t lo = 0, hi = rain_embed_count;
  while (lo < hi) {
    int64_t mid = lo + (hi - lo) / 2;
    const RainEmbed *e = &rain_embed_table[mid];
    int64_t n = e->id_len < id->len ? e->id_len : id->len;
    int c = n ? memcmp(e->id, id->ptr, (size_t)n) : 0;
    if (c == 0) c = e->id_len < id->len ? -1 : e->id_len > id->len ? 1 : 0;
    if (c == 0) {
      if (e->disk) {
        Buf b = {0};
        int err = os_read_all((char *)e->disk, &b);
        os_error_last = err;
        os_bytes(out, b.ptr, err ? 0 : b.len);
        buf_free(&b);
      } else {
        os_error_last = 0;
        os_bytes(out, e->data, (size_t)e->len);
      }
      return;
    }
    if (c < 0) lo = mid + 1;
    else hi = mid;
  }
  os_error_last = ENOENT;
  os_bytes(out, "", 0);
}

#if RAIN_WINDOWS
typedef WinStat OsStat;
#else
typedef struct stat OsStat;
#endif

// What `Os.file_info` and `Os.fd_info` give about a file.
static void os_push_stat(RainArray *a, const OsStat *st) {
  int64_t kind;
  switch (st->st_mode & S_IFMT) {
  case S_IFREG: kind = 1; break;
  case S_IFDIR: kind = 2; break;
  case S_IFLNK: kind = 3; break;
  case S_IFIFO: kind = 4; break;
  case S_IFSOCK: kind = 5; break;
  case S_IFCHR: kind = 6; break;
  case S_IFBLK: kind = 7; break;
  default: kind = 0;
  }
  os_push_int(a, kind);
  os_push_int(a, (int64_t)st->st_size);
#ifdef __APPLE__
  os_push_int(a, (int64_t)st->st_mtimespec.tv_sec);
  os_push_int(a, (int64_t)st->st_mtimespec.tv_nsec);
#elif RAIN_WINDOWS
  os_push_int(a, st->st_mtime);
  os_push_int(a, st->st_mtime_ns);
#else
  os_push_int(a, (int64_t)st->st_mtim.tv_sec);
  os_push_int(a, (int64_t)st->st_mtim.tv_nsec);
#endif
  os_push_int(a, (int64_t)(st->st_mode & 07777));
  // Which file it is: `Dir.glob` tells folders apart by these, so a
  // symlink loop is entered once (security review finding 28).
  os_push_int(a, (int64_t)st->st_dev);
  os_push_int(a, (int64_t)st->st_ino);
}

void rain_os_file_info(RainArray *out, const RainStr *path, int32_t follow) {
  RainArray a = {0};
  char *p = os_cstr(path);
#if RAIN_TEST_WORLD
  if (test_world_files && p) {
    mem_file_info(out, p, follow);
    free(p);
    return;
  }
#endif
  OsStat st;
  int r = p ? (follow ? stat(p, &st) : lstat(p, &st)) : (errno = EINVAL, -1);
  free(p);
  if (r < 0) {
    os_error_last = errno;
    *out = a;
    return;
  }
  os_error_last = 0;
  os_push_stat(&a, &st);
  *out = a;
}

void rain_os_fd_info(RainArray *out, int64_t fd) {
  RainArray a = {0};
#if RAIN_TEST_WORLD
  if (fd >= MEM_FD_BASE) {
    mem_fd_info(out, fd);
    return;
  }
#endif
  OsStat st;
  int r = fstat(os_fd(fd), &st);
  os_error_last = r < 0 ? errno : 0;
  if (r == 0) os_push_stat(&a, &st);
  *out = a;
}

static int os_name_cmp(const void *x, const void *y) {
  const RainStr *a = x, *b = y;
  int64_t n = a->len < b->len ? a->len : b->len;
  int c = n ? memcmp(a->ptr, b->ptr, (size_t)n) : 0;
  if (c) return c;
  return a->len < b->len ? -1 : a->len > b->len;
}

#if RAIN_WINDOWS
static int os_list_entry(void *to, const wchar_t *name, size_t n) {
  RainArray *a = to;
  char *t = win_utf8_n(name, n);
  if (!t) out_of_memory();
  rain_array_reserve(a, (int64_t)sizeof(RainStr), 1);
  str_from((RainStr *)(a->ptr + a->len * (int64_t)sizeof(RainStr)), t, strlen(t));
  a->len++;
  free(t);
  return 0;
}
#endif

void rain_os_list_dir(RainArray *out, const RainStr *path) {
  RainArray a = {0};
  char *p = os_cstr(path);
#if RAIN_TEST_WORLD
  if (test_world_files && p) {
    mem_list_dir(out, p);
    free(p);
    return;
  }
#endif
#if RAIN_WINDOWS
  HANDLE d = p ? win_open_dir(p) : (errno = EINVAL, INVALID_HANDLE_VALUE);
  free(p);
  int e = d == INVALID_HANDLE_VALUE || win_each_entry(d, os_list_entry, &a) < 0 ? errno : 0;
  if (d != INVALID_HANDLE_VALUE) CloseHandle(d);
  if (e) {
    for (int64_t i = 0; i < a.len; i++) rain_str_drop((RainStr *)a.ptr + i);
    a.len = 0;
    os_error_last = e;
    *out = a;
    return;
  }
#else
  DIR *d = p ? opendir(p) : (errno = EINVAL, (DIR *)0);
  free(p);
  if (!d) {
    os_error_last = errno;
    *out = a;
    return;
  }
  struct dirent *e;
  while ((e = readdir(d))) {
    if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
    Buf t = {0};
    utf8_lossy(&t, (const unsigned char *)e->d_name, strlen(e->d_name), 1);
    rain_array_reserve(&a, (int64_t)sizeof(RainStr), 1);
    buf_into(&t, (RainStr *)(a.ptr + a.len * (int64_t)sizeof(RainStr)));
    a.len++;
  }
  closedir(d);
#endif
  if (a.len > 1) qsort(a.ptr, (size_t)a.len, sizeof(RainStr), os_name_cmp);
  os_error_last = 0;
  *out = a;
}

static void os_lossy(RainStr *out, const char *s, size_t n) {
  Buf t = {0};
  utf8_lossy(&t, (const unsigned char *)s, n, 1);
  buf_into(&t, out);
}

void rain_os_real_path(RainStr *out, const RainStr *path) {
  char *p = os_cstr(path);
#if RAIN_TEST_WORLD
  if (test_world_files && p) {
    mem_real_path(out, p);
    free(p);
    return;
  }
#endif
  char *r = p ? realpath(p, 0) : (errno = EINVAL, (char *)0);
  free(p);
  if (!r) {
    os_error_last = errno;
    out->ptr = 0;
    out->len = out->cap = 0;
    return;
  }
  os_error_last = 0;
  os_lossy(out, r, strlen(r));
  free(r);
}

void rain_os_read_link(RainStr *out, const RainStr *path) {
  char *p = os_cstr(path);
#if RAIN_TEST_WORLD
  if (test_world_files && p) {
    mem_read_link(out, p);
    free(p);
    return;
  }
#endif
#if RAIN_WINDOWS
  char *buf = p ? win_read_link(p) : (errno = EINVAL, (char *)0);
  ssize_t n = buf ? (ssize_t)strlen(buf) : -1;
#else
  char buf[4096];
  ssize_t n = p ? readlink(p, buf, sizeof buf) : (errno = EINVAL, -1);
#endif
  free(p);
  if (n < 0) {
    os_error_last = errno;
    out->ptr = 0;
    out->len = out->cap = 0;
    return;
  }
  os_error_last = 0;
  os_lossy(out, buf, (size_t)n);
#if RAIN_WINDOWS
  free(buf);
#endif
}

int32_t rain_os_access(const RainStr *path, int64_t mode) {
  char *p = os_cstr(path);
  if (!p) return 0;
#if RAIN_TEST_WORLD
  if (test_world_files) {
    int32_t r = mem_access(p, mode);
    free(p);
    return r;
  }
#endif
#if RAIN_WINDOWS
  int m = (int)mode;
#else
  int m = mode == 1 ? R_OK : mode == 2 ? W_OK : mode == 4 ? X_OK : F_OK;
#endif
  int r = access(p, m) == 0;
  free(p);
  return r;
}

void rain_os_cwd(RainStr *out) {
#if RAIN_TEST_WORLD
  if (test_world_files) {
    mem_get_cwd(out);
    return;
  }
#endif
#if RAIN_WINDOWS
  char *buf = win_cwd();
  if (!buf) {
#else
  char buf[4096];
  if (!getcwd(buf, sizeof buf)) {
#endif
    os_error_last = errno;
    out->ptr = 0;
    out->len = out->cap = 0;
    return;
  }
  os_error_last = 0;
  os_lossy(out, buf, strlen(buf));
#if RAIN_WINDOWS
  free(buf);
#endif
}

#define OS_STATUS(call) ((call) < 0 ? -(int64_t)errno : 0)

int64_t rain_os_chdir(const RainStr *path) {
  char *p = os_cstr(path);
  if (!p) return -EINVAL;
#if RAIN_TEST_WORLD
  if (test_world_files) {
    int64_t r = mem_chdir(p);
    free(p);
    return r;
  }
#endif
  int64_t r = OS_STATUS(chdir(p));
  free(p);
  return r;
}

int64_t rain_os_open_read(const RainStr *path) {
  char *p = os_cstr(path);
  if (!p) return -EINVAL;
#if RAIN_TEST_WORLD
  if (test_world_files) {
    int64_t r = mem_open_locked(p, 1, 0, 0, 0, 0, 0, 0);
    free(p);
    return r;
  }
#endif
  int fd = open(p, O_RDONLY | O_CLOEXEC);
  int64_t r = fd < 0 ? -(int64_t)errno : fd;
  free(p);
  return r;
}

int64_t rain_os_open_write(const RainStr *path, int64_t f, int64_t perm) {
  char *p = os_cstr(path);
  if (!p) return -EINVAL;
#if RAIN_TEST_WORLD
  if (test_world_files) {
    int64_t r = mem_open_locked(p, (f & 16) != 0, 1, (f & 1) != 0, (f & 2) != 0, (f & 4) != 0, (f & 8) != 0, perm);
    free(p);
    return r;
  }
#endif
  int flags = O_CLOEXEC | ((f & 16) ? O_RDWR : O_WRONLY);
  if (f & 1) flags |= O_APPEND;
  if (f & 2) flags |= O_CREAT;
  if (f & 4) flags |= O_TRUNC;
  if (f & 8) flags |= O_EXCL;
  int fd = open(p, flags, (unsigned)perm);
  int64_t r = fd < 0 ? -(int64_t)errno : fd;
  free(p);
  return r;
}

void rain_os_fd_read(RainArray *out, int64_t fd, int64_t max) {
#if RAIN_TEST_WORLD
  if (fd >= MEM_FD_BASE) {
    mem_fd_read(out, fd, max);
    return;
  }
#endif
  if (dev_dead_fd(fd)) fd = -1;
  if (max < 0) max = 0;
  if (max > (1 << 30)) max = 1 << 30;
  char *buf = malloc((size_t)max + 1);
  if (!buf) out_of_memory();
  ssize_t n;
  do {
    n = read((int)fd, buf, (size_t)max);
  } while (n < 0 && errno == EINTR);
  os_error_last = n < 0 ? errno : 0;
  os_bytes(out, buf, n < 0 ? 0 : (size_t)n);
  free(buf);
}

int64_t rain_os_fd_seek(int64_t fd, int64_t off, int64_t whence) {
#if RAIN_TEST_WORLD
  if (fd >= MEM_FD_BASE) return mem_fd_seek(fd, off, whence);
#endif
  int w = whence == 1 ? SEEK_CUR : whence == 2 ? SEEK_END : SEEK_SET;
  off_t r = lseek(os_fd(fd), (off_t)off, w);
  return r < 0 ? -(int64_t)errno : (int64_t)r;
}

int64_t rain_os_fd_close(int64_t fd) {
#if RAIN_TEST_WORLD
  if (fd >= MEM_FD_BASE) return mem_fd_close(fd);
#endif
#if !RAIN_ONE_THREAD
  claims_closing(fd);
#endif
  if (dev_close_dead(fd)) return 0;
#if !RAIN_KQUEUE && !RAIN_ONE_THREAD
  // Files aren't waited on, but `Net.wait_*` takes any descriptor: one
  // that was is forgotten by the pollers as a socket's is.
  if (fd >= 0) fd_closing((int)fd);
#endif
  return OS_STATUS(close((int)fd));
}

static int64_t os_write_fd(int fd, const char *s, size_t n) {
  size_t done = 0;
  while (done < n) {
    ssize_t w = write(fd, s + done, n - done);
    if (w < 0) {
      if (errno == EINTR) continue;
      return -(int64_t)errno;
    }
    done += (size_t)w;
  }
  return (int64_t)done;
}

int64_t rain_os_fd_write(int64_t fd, const RainArray *data) {
#if RAIN_TEST_WORLD
  if (fd >= MEM_FD_BASE) return mem_fd_write_locked(fd, data->ptr, (size_t)data->len);
#endif
  return os_write_fd(os_fd(fd), data->ptr, (size_t)data->len);
}

static int64_t os_write_path(const RainStr *path, const char *s, size_t n, int32_t append) {
  char *p = os_cstr(path);
  if (!p) return -EINVAL;
#if RAIN_TEST_WORLD
  if (test_world_files) {
    int64_t r = mem_write_locked(p, s, n, append);
    free(p);
    return r;
  }
#endif
  int fd = open(p, O_WRONLY | O_CREAT | O_CLOEXEC | (append ? O_APPEND : O_TRUNC), 0644);
  free(p);
  if (fd < 0) return -(int64_t)errno;
  int64_t r = os_write_fd(fd, s, n);
  close(fd);
  return r < 0 ? r : 0;
}

int64_t rain_os_write_file(const RainStr *path, const RainStr *data, int32_t append) {
  return os_write_path(path, data->ptr, (size_t)data->len, append);
}

int64_t rain_os_write_bytes(const RainStr *path, const RainArray *data, int32_t append) {
  return os_write_path(path, data->ptr, (size_t)data->len, append);
}

int64_t rain_os_delete(const RainStr *path) {
  char *p = os_cstr(path);
  if (!p) return -EINVAL;
#if RAIN_TEST_WORLD
  if (test_world_files) {
    int64_t r = mem_delete(p);
    free(p);
    return r;
  }
#endif
  int64_t r = OS_STATUS(unlink(p));
  free(p);
  return r;
}

int64_t rain_os_rmdir(const RainStr *path) {
  char *p = os_cstr(path);
  if (!p) return -EINVAL;
#if RAIN_TEST_WORLD
  if (test_world_files) {
    int64_t r = mem_rmdir(p);
    free(p);
    return r;
  }
#endif
  int64_t r = OS_STATUS(rmdir(p));
  free(p);
  return r;
}

#if !RAIN_WINDOWS  // `win_remove_tree`
/* Deletes the entry `name` in the folder `parent` and, if it's a folder,
   everything in it, through descriptors: each folder is opened with
   O_NOFOLLOW relative to the one holding it and its entries are removed
   with unlinkat, so a symlink swapped in for a folder while the tree is
   being removed is unlinked itself, never followed out of the tree (Rust's
   CVE-2022-21658 fix). 0 or a negative error number. */
static int64_t remove_tree_at(int parent, const char *name) {
  if (unlinkat(parent, name, 0) == 0) return 0;
  int e = errno;
  /* unlink on a folder: EPERM (macOS, POSIX) or EISDIR (Linux). */
  if (e != EPERM && e != EISDIR) return -e;
  int fd = openat(parent, name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
  if (fd < 0) return errno == ENOTDIR || errno == ELOOP ? -e : -errno;
  DIR *d = fdopendir(fd);
  if (!d) {
    int64_t r = -errno;
    close(fd);
    return r;
  }
  int64_t r = 0;
  /* Removing entries while reading a folder may make readdir skip some on
     some file systems, so read it again while a pass removed something. */
  for (int pass = 0; pass < 64; pass++) {
    int removed = 0;
    struct dirent *ent;
    errno = 0;
    while ((ent = readdir(d)) != NULL) {
      if (!strcmp(ent->d_name, ".") || !strcmp(ent->d_name, "..")) continue;
      r = remove_tree_at(dirfd(d), ent->d_name);
      if (r < 0) break;
      removed++;
      errno = 0;
    }
    if (r < 0) break;
    if (errno != 0) {
      r = -errno;
      break;
    }
    if (unlinkat(parent, name, AT_REMOVEDIR) == 0) {
      closedir(d);
      return 0;
    }
    r = -errno;
    if (r != -ENOTEMPTY && r != -EEXIST) break;
    if (!removed) break;
    rewinddir(d);
    r = 0;
  }
  closedir(d);
  return r;
}
#endif

int64_t rain_os_remove_tree(const RainStr *path) {
  char *p = os_cstr(path);
  if (!p) return -EINVAL;
#if RAIN_TEST_WORLD
  if (test_world_files) {
    int64_t r = mem_remove_tree(p);
    free(p);
    return r;
  }
#endif
#if RAIN_WINDOWS
  int64_t r = OS_STATUS(win_remove_tree(p));
#else
  int64_t r = remove_tree_at(AT_FDCWD, p);
#endif
  free(p);
  return r;
}

int64_t rain_os_mkdir(const RainStr *path, int64_t mode) {
  char *p = os_cstr(path);
  if (!p) return -EINVAL;
#if RAIN_TEST_WORLD
  if (test_world_files) {
    int64_t r = mem_mkdir(p, mode);
    free(p);
    return r;
  }
#endif
  int64_t r = OS_STATUS(mkdir(p, (mode_t)mode));
  free(p);
  return r;
}

int64_t rain_os_chmod(const RainStr *path, int64_t mode) {
  char *p = os_cstr(path);
  if (!p) return -EINVAL;
#if RAIN_TEST_WORLD
  if (test_world_files) {
    int64_t r = mem_chmod(p, mode);
    free(p);
    return r;
  }
#endif
  int64_t r = OS_STATUS(chmod(p, (mode_t)mode));
  free(p);
  return r;
}

int64_t rain_os_rename(const RainStr *from, const RainStr *to) {
  char *a = os_cstr(from), *b = os_cstr(to);
#if RAIN_TEST_WORLD
  if (test_world_files && a && b) {
    int64_t r = mem_rename(a, b);
    free(a);
    free(b);
    return r;
  }
#endif
  int64_t r = a && b ? OS_STATUS(rename(a, b)) : -EINVAL;
  free(a);
  free(b);
  return r;
}

int64_t rain_os_symlink(const RainStr *target, const RainStr *link) {
  char *a = os_cstr(target), *b = os_cstr(link);
#if RAIN_TEST_WORLD
  if (test_world_files && a && b) {
    int64_t r = mem_symlink(a, b);
    free(a);
    free(b);
    return r;
  }
#endif
  int64_t r = a && b ? OS_STATUS(symlink(a, b)) : -EINVAL;
  free(a);
  free(b);
  return r;
}

#if !RAIN_WINDOWS
static struct timespec os_timespec(int64_t ns) {
  int64_t sec = ns / 1000000000, rem = ns % 1000000000;
  if (rem < 0) rem += 1000000000, sec -= 1;
  struct timespec t = {(time_t)sec, (long)rem};
  return t;
}
#endif

// Access and modification times apart, of a symlink itself unless
// `follow`.
int64_t rain_os_set_times(const RainStr *path, int64_t atime, int64_t mtime, int32_t follow) {
  char *p = os_cstr(path);
  if (!p) return -EINVAL;
#if RAIN_TEST_WORLD
  if (test_world_files) {
    int64_t r = mem_set_times(p, atime, mtime, follow);
    free(p);
    return r;
  }
#endif
#if RAIN_WINDOWS
  int64_t r = OS_STATUS(win_set_times(p, atime, mtime, follow));
#else
  struct timespec t[2] = {os_timespec(atime), os_timespec(mtime)};
  int64_t r = OS_STATUS(utimensat(AT_FDCWD, p, t, follow ? 0 : AT_SYMLINK_NOFOLLOW));
#endif
  free(p);
  return r;
}

int64_t rain_os_set_mtime(const RainStr *path, int64_t ns) {
  return rain_os_set_times(path, ns, ns, 1);
}

int64_t rain_os_link(const RainStr *target, const RainStr *link_path) {
  char *a = os_cstr(target), *b = os_cstr(link_path);
#if RAIN_TEST_WORLD
  if (test_world_files && a && b) {
    int64_t r = mem_link(a, b);
    free(a);
    free(b);
    return r;
  }
#endif
  int64_t r = a && b ? OS_STATUS(link(a, b)) : -EINVAL;
  free(a);
  free(b);
  return r;
}

int64_t rain_os_fd_truncate(int64_t fd, int64_t size) {
#if RAIN_TEST_WORLD
  if (fd >= MEM_FD_BASE) return mem_fd_truncate(fd, size);
#endif
  return OS_STATUS(ftruncate(os_fd(fd), (off_t)size));
}

int64_t rain_os_fd_chmod(int64_t fd, int64_t mode) {
#if RAIN_TEST_WORLD
  if (fd >= MEM_FD_BASE) return mem_fd_chmod(fd, mode);
#endif
  return OS_STATUS(fchmod(os_fd(fd), (mode_t)mode));
}

// `fsync`, or `fdatasync` where the system has it (Linux) for data only.
int64_t rain_os_fd_sync(int64_t fd, int32_t data_only) {
#if RAIN_TEST_WORLD
  if (fd >= MEM_FD_BASE) return mem_fd_sync(fd);
#endif
  int d = os_fd(fd);
#if defined(__linux__)
  if (data_only) return OS_STATUS(fdatasync(d));
#endif
  (void)data_only;
  return OS_STATUS(fsync(d));
}

// A lock without waiting: 0, 1 when another lock is in the way, or
// -errno. WASI has no `flock`.
int64_t rain_os_fd_flock(int64_t fd, int64_t op) {
#if RAIN_TEST_WORLD
  if (fd >= MEM_FD_BASE) return mem_fd_flock(fd, op);
#endif
#if RAIN_WINDOWS
  return win_flock(os_fd(fd), op);
#elif RAIN_ONE_THREAD
  (void)fd, (void)op;
  return -ENOSYS;
#else
  int o = op == 1 ? LOCK_SH : op == 2 ? LOCK_EX : LOCK_UN;
  if (flock(os_fd(fd), o | LOCK_NB) == 0) return 0;
  return errno == EWOULDBLOCK ? 1 : -(int64_t)errno;
#endif
}

// ----- the world a test sees -----
//
// Only in programs `rain test` builds (the runtime compiled with
// RAIN_TEST_WORLD, crates/driver/src/native.rs): nothing of it is in a
// program `rain build`, `rain run` or `rain dev` makes, and nothing at run
// time can turn it on.
// In a test server's child running a test (`child_case`), the program sees
// a world of its own, so a test gives the same result on every run and its
// result can be cached (docs/testing.md): a wall clock that starts at
// 2027-01-01 00:00:00 UTC and moves 1 microsecond at each reading, by each
// sleep and by `Os.clock_advance` (`Time.advance_test_clock`), random bytes
// from a fixed seed, an environment that starts empty and holds what the
// test sets, UTC as the local time zone, and files in memory ("the files a
// test sees", above). The monotonic clock stays real
// (it times deadlines the scheduler waits on), and programs a test runs get
// the real environment. A test asks for the real ones with
// `Os.real_clock`, `real_random` and `real_env` (`Time.use_real_clock`,
// `Random.use_real_source`, `ENV.use_real`), which do nothing elsewhere.
#if RAIN_TEST_WORLD
static int test_world_clock, test_world_random, test_world_env;
static int64_t test_world_clock_ns = 1798761600LL * 1000000000LL; // 2027-01-01
static uint64_t test_world_random_state = 0x5241494e54455354ULL; // "RAINTEST"
// "NAME=VALUE" strings, unsorted.
static char **test_world_vars;
static size_t test_world_vars_len;

static void test_world_sleep(int64_t ns) {
  if (test_world_clock) __atomic_fetch_add(&test_world_clock_ns, ns, __ATOMIC_SEQ_CST);
}

// Starts test `index`'s world: its files are in memory unless `rain test`
// listed it in `RAIN_TEST_REAL_FILES` (see "the files a test sees").
static void test_world_start(int64_t index) {
  test_world_clock = test_world_random = test_world_env = 1;
  const char *real = getenv("RAIN_TEST_REAL_FILES");
  for (const char *p = real; p && *p;) {
    char *end;
    int64_t i = strtoll(p, &end, 10);
    if (end == p) break;
    if (i == index) return;
    p = *end == ',' ? end + 1 : end;
  }
  test_world_files = 1;
  mem_start();
}

void rain_os_real_files(void) {
  MEM_LOCK();
  mem_use_real();
  MEM_UNLOCK();
}

void rain_os_real_clock(void) { test_world_clock = 0; }
void rain_os_real_random(void) { test_world_random = 0; }
void rain_os_real_env(void) {
  env_write();
  test_world_env = 0;
  for (size_t i = 0; i < test_world_vars_len; i++) free(test_world_vars[i]);
  free(test_world_vars);
  test_world_vars = 0;
  test_world_vars_len = 0;
  env_done();
}

// Moves the test's clock forward; 0 if it's the real one.
int32_t rain_os_clock_advance(int64_t ns) {
  if (!test_world_clock || ns < 0) return 0;
  __atomic_fetch_add(&test_world_clock_ns, ns, __ATOMIC_SEQ_CST);
  return 1;
}

// A variable's value in the test's environment, or 0 (under the lock).
static const char *test_world_var(const char *n) {
  size_t k = strlen(n);
  for (size_t i = 0; i < test_world_vars_len; i++)
    if (strncmp(test_world_vars[i], n, k) == 0 && test_world_vars[i][k] == '=')
      return test_world_vars[i] + k + 1;
  return 0;
}

static int64_t test_world_var_index(const char *n) {
  size_t k = strlen(n);
  for (size_t i = 0; i < test_world_vars_len; i++)
    if (strncmp(test_world_vars[i], n, k) == 0 && test_world_vars[i][k] == '=') return (int64_t)i;
  return -1;
}

static void test_world_set(const char *n, const char *v) {
  // As `setenv` refuses them.
  if (!*n || strchr(n, '=')) return;
  size_t k = strlen(n), m = strlen(v);
  char *e = malloc(k + m + 2);
  if (!e) out_of_memory();
  memcpy(e, n, k);
  e[k] = '=';
  memcpy(e + k + 1, v, m + 1);
  env_write();
  int64_t i = test_world_var_index(n);
  if (i >= 0) {
    free(test_world_vars[i]);
    test_world_vars[i] = e;
  } else {
    char **t = realloc(test_world_vars, (test_world_vars_len + 1) * sizeof *t);
    if (!t) out_of_memory();
    test_world_vars = t;
    test_world_vars[test_world_vars_len++] = e;
  }
  env_done();
}

static void test_world_unset(const char *n) {
  env_write();
  int64_t i = test_world_var_index(n);
  if (i >= 0) {
    free(test_world_vars[i]);
    test_world_vars[i] = test_world_vars[--test_world_vars_len];
  }
  env_done();
}

// SplitMix64: not secure, which a test's own random bytes needn't be.
static void test_world_fill(char *buf, int64_t n) {
  for (int64_t done = 0; done < n; done += 8) {
    uint64_t z = __atomic_add_fetch(&test_world_random_state, 0x9e3779b97f4a7c15ULL,
                                    __ATOMIC_SEQ_CST);
    z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9ULL;
    z = (z ^ (z >> 27)) * 0x94d049bb133111ebULL;
    z ^= z >> 31;
    memcpy(buf + done, &z, n - done < 8 ? (size_t)(n - done) : 8);
  }
}
#else
// The real world is the only one: asking for it changes nothing, and the
// clock can't be moved.
void rain_os_real_clock(void) {}
void rain_os_real_random(void) {}
void rain_os_real_env(void) {}
void rain_os_real_files(void) {}
int32_t rain_os_clock_advance(int64_t ns) {
  (void)ns;
  return 0;
}
#endif

int32_t rain_os_env_has(const RainStr *name) {
  char *n = os_cstr(name);
  if (!n) return 0;
  env_read();
#if RAIN_WINDOWS
  char *v = win_getenv(n);
  int r = v != 0;
  free(v);
#else
  int r = getenv(n) != 0;
#endif
#if RAIN_TEST_WORLD
  if (test_world_env) r = test_world_var(n) != 0;
#endif
  env_done();
  free(n);
  return r;
}

// The value is copied while the environment is locked (see `env_lock`).
void rain_os_env_get(RainStr *out, const RainStr *name) {
  char *n = os_cstr(name);
  out->ptr = 0;
  out->len = out->cap = 0;
  if (!n) return;
  env_read();
#if RAIN_WINDOWS
  char *real = win_getenv(n);
  const char *v = real;
#else
  const char *v = getenv(n);
#endif
#if RAIN_TEST_WORLD
  if (test_world_env) v = test_world_var(n);
#endif
  if (v) os_lossy(out, v, strlen(v));
#if RAIN_WINDOWS
  free(real);
#endif
  env_done();
  free(n);
}

void rain_os_env_set(const RainStr *name, const RainStr *value) {
  char *n = os_cstr(name), *v = os_cstr(value);
#if RAIN_TEST_WORLD
  if (n && v && test_world_env) {
    test_world_set(n, v);
    free(n);
    free(v);
    return;
  }
#endif
  if (n && v) {
    env_write();
#if RAIN_WINDOWS
    win_setenv(n, v);
#else
    setenv(n, v, 1);
#endif
    env_done();
  }
  free(n);
  free(v);
}

void rain_os_env_unset(const RainStr *name) {
  char *n = os_cstr(name);
#if RAIN_TEST_WORLD
  if (n && test_world_env) {
    test_world_unset(n);
    free(n);
    return;
  }
#endif
  if (n) {
    env_write();
#if RAIN_WINDOWS
    win_setenv(n, 0);
#else
    unsetenv(n);
#endif
    env_done();
  }
  free(n);
}

#if !RAIN_WINDOWS
extern char **environ;
#endif

void rain_os_env_keys(RainArray *out) {
  RainArray a = {0};
  env_read();
#if RAIN_WINDOWS
  // Freed below: "NAME=VALUE" strings one after the other, copied apart.
  wchar_t *block = GetEnvironmentStringsW();
  if (!block) out_of_memory();
  size_t vars = 0, k = 0;
  for (wchar_t *w = block; *w; w += wcslen(w) + 1) vars++;
  char **real = calloc(vars + 1, sizeof *real);
  if (!real) out_of_memory();
  // `=C:=C:\\folder` and the like are cmd.exe's, a drive's current folder.
  for (wchar_t *w = block; *w; w += wcslen(w) + 1)
    if (*w != '=' && !(real[k++] = win_utf8(w))) out_of_memory();
  FreeEnvironmentStringsW(block);
  char **from = real;
#else
  char **from = environ;
#endif
  size_t from_len = (size_t)-1;
#if RAIN_TEST_WORLD
  if (test_world_env) {
    from = test_world_vars;
    from_len = test_world_vars_len;
  }
#endif
  for (char **e = from; e && (size_t)(e - from) < from_len && *e; e++) {
    const char *eq = strchr(*e, '=');
    size_t n = eq ? (size_t)(eq - *e) : strlen(*e);
    Buf t = {0};
    utf8_lossy(&t, (const unsigned char *)*e, n, 1);
    rain_array_reserve(&a, (int64_t)sizeof(RainStr), 1);
    buf_into(&t, (RainStr *)(a.ptr + a.len * (int64_t)sizeof(RainStr)));
    a.len++;
  }
#if RAIN_WINDOWS
  for (size_t i = 0; i < k; i++) free(real[i]);
  free(real);
#endif
  env_done();
  if (a.len > 1) qsort(a.ptr, (size_t)a.len, sizeof(RainStr), os_name_cmp);
  // Without duplicates.
  int64_t kept = 0;
  RainStr *v = (RainStr *)a.ptr;
  for (int64_t i = 0; i < a.len; i++) {
    if (kept > 0 && os_name_cmp(&v[kept - 1], &v[i]) == 0) {
      rain_str_drop(&v[i]);
      continue;
    }
    v[kept++] = v[i];
  }
  a.len = kept;
  *out = a;
}

int64_t rain_os_clock_real(void) {
#if RAIN_TEST_WORLD
  if (test_world_clock) return __atomic_fetch_add(&test_world_clock_ns, 1000, __ATOMIC_SEQ_CST);
#endif
#if RAIN_WINDOWS
  return win_clock_real();
#else
  struct timespec ts;
  clock_gettime(CLOCK_REALTIME, &ts);
  return (int64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
#endif
}
int64_t rain_os_clock_mono(void) { return mono_ns(); }

// What `File.tempname` mixes into its random part so a name can't repeat
// one another process left: the process id (high 32 bits) and the
// monotonic clock. 0 for a test's in-memory files, which start empty.
int64_t rain_os_pid(void);
int64_t rain_os_temp_salt(void) {
#if RAIN_TEST_WORLD
  if (test_world_files) return 0;
#endif
  return (int64_t)((uint64_t)rain_os_pid() << 32) | (rain_os_clock_mono() & 0xffffffff);
}

// `n` bytes from the system's secure source (`getentropy`, 256 at a time),
// or in a test, from its fixed seed.
void rain_os_random_bytes(RainArray *out, int64_t n) {
  if (n < 0) n = 0;
  if (n > (1 << 30)) n = 1 << 30;
  char *buf = malloc((size_t)n + 1);
  if (!buf) out_of_memory();
  int real = 1;
#if RAIN_TEST_WORLD
  if (test_world_random) {
    test_world_fill(buf, n);
    real = 0;
  }
#endif
  for (int64_t done = 0; real && done < n; done += 256) {
    size_t k = n - done < 256 ? (size_t)(n - done) : 256;
    if (getentropy(buf + done, k) != 0) {
      write_all(2, "rain: getentropy failed\n", 24);
      abort();
    }
  }
  os_bytes(out, buf, (size_t)n);
  free(buf);
}

// Whether a test's local zone stands in for the system's (it's UTC).
static int os_local_zone_hidden(void) {
#if RAIN_TEST_WORLD
  return test_world_clock;
#else
  return 0;
#endif
}

#if RAIN_WINDOWS
// ----- Windows' time zones -----
//
// Windows has its own zones, in the registry, and no IANA files. A zone's
// rules are made into the file format `Time::Location` reads (TZif), so
// nothing above sees the difference.

// Windows' zones, each `NAME|STANDARD|DAYLIGHT|IANA NAMES` with the
// abbreviations tzdata uses; `NAME` is without its " Standard Time", or
// after `=` whole. The first IANA name of a zone's first line is the one
// CLDR gives for it. Made by tools/windows/zones.py from release 49 of
// CLDR's windowsZones.xml (Unicode License v3; see NOTICE), for 2027. A
// Windows without a zone's updates doesn't have it: loading it is ENOENT.
static const char win_zones[] =
    "AUS Central|ACST|ACST|Australia/Darwin\0"
    "AUS Eastern|AEST|AEDT|Australia/Sydney Australia/Melbourne\0"
    "Afghanistan|+0430|+0430|Asia/Kabul\0"
    "Alaskan|AKST|AKDT|America/Anchorage America/Juneau America/Metlakatla America/Nome Ameri"
    "ca/Sitka America/Yakutat\0"
    "Alberta|CST|CST|America/Edmonton America/Inuvik\0"
    "Aleutian|HST|HDT|America/Adak\0"
    "Altai|+07|+07|Asia/Barnaul\0"
    "Arab|+03|+03|Asia/Riyadh Asia/Aden Asia/Bahrain Asia/Kuwait Asia/Qatar\0"
    "Arabian|+04|+04|Asia/Dubai Asia/Muscat Etc/GMT-4\0"
    "Arabic|+03|+03|Asia/Baghdad\0"
    "Argentina|-03|-03|America/Buenos_Aires America/Argentina/La_Rioja America/Argentina/Rio_"
    "Gallegos America/Argentina/Salta America/Argentina/San_Juan America/Argentina/San_Luis A"
    "merica/Argentina/Tucuman America/Argentina/Ushuaia America/Catamarca America/Cordoba Ame"
    "rica/Jujuy America/Mendoza\0"
    "Astrakhan|+04|+04|Europe/Astrakhan Europe/Ulyanovsk\0"
    "Atlantic|AST|ADT|America/Halifax America/Glace_Bay America/Goose_Bay America/Moncton Ame"
    "rica/Thule Atlantic/Bermuda\0"
    "Aus Central W.|+0845|+0845|Australia/Eucla\0"
    "Azerbaijan|+04|+04|Asia/Baku\0"
    "Azores|-01|+00|Atlantic/Azores\0"
    "Azores|-02|-01|America/Scoresbysund\0"
    "Bahia|-03|-03|America/Bahia\0"
    "Bangladesh|+06|+06|Asia/Dhaka Asia/Thimphu\0"
    "Belarus|+03|+03|Europe/Minsk\0"
    "Bougainville|+11|+11|Pacific/Bougainville\0"
    "British Columbia|MST|MST|America/Vancouver\0"
    "Canada Central|CST|CST|America/Regina America/Swift_Current\0"
    "Cape Verde|-01|-01|Atlantic/Cape_Verde Etc/GMT+1\0"
    "Caucasus|+04|+04|Asia/Yerevan\0"
    "Cen. Australia|ACST|ACDT|Australia/Adelaide Australia/Broken_Hill\0"
    "Central America|CST|CST|America/Guatemala America/Belize America/Costa_Rica America/El_S"
    "alvador America/Managua America/Tegucigalpa\0"
    "Central America|-06|-06|Etc/GMT+6 Pacific/Galapagos\0"
    "Central Asia|+06|+06|Asia/Bishkek Asia/Urumqi Etc/GMT-6 Indian/Chagos\0"
    "Central Asia|+05|+05|Antarctica/Vostok\0"
    "Central Brazilian|-04|-04|America/Cuiaba America/Campo_Grande\0"
    "Central Europe|CET|CEST|Europe/Budapest Europe/Belgrade Europe/Bratislava Europe/Ljublja"
    "na Europe/Podgorica Europe/Prague Europe/Tirane\0"
    "Central European|CET|CEST|Europe/Warsaw Europe/Sarajevo Europe/Skopje Europe/Zagreb\0"
    "Central Pacific|+11|+11|Pacific/Guadalcanal Etc/GMT-11 Pacific/Efate Pacific/Kosrae Paci"
    "fic/Noumea Pacific/Ponape\0"
    "Central Pacific|+08|+08|Antarctica/Casey\0"
    "Central|CST|CDT|America/Chicago America/Indiana/Knox America/Indiana/Tell_City America/M"
    "atamoros America/Menominee America/North_Dakota/Beulah America/North_Dakota/Center Ameri"
    "ca/North_Dakota/New_Salem America/Ojinaga America/Rankin_Inlet America/Resolute\0"
    "=Central Standard Time (Mexico)|CST|CST|America/Mexico_City America/Bahia_Banderas Ameri"
    "ca/Chihuahua America/Merida America/Monterrey\0"
    "Chatham Islands|+1245|+1345|Pacific/Chatham\0"
    "China|CST|CST|Asia/Shanghai Asia/Macau\0"
    "China|HKT|HKT|Asia/Hong_Kong\0"
    "Cuba|CST|CDT|America/Havana\0"
    "Dateline|-12|-12|Etc/GMT+12\0"
    "E. Africa|EAT|EAT|Africa/Nairobi Africa/Addis_Ababa Africa/Asmera Africa/Dar_es_Salaam A"
    "frica/Djibouti Africa/Kampala Africa/Mogadishu Indian/Antananarivo Indian/Comoro Indian/"
    "Mayotte\0"
    "E. Africa|+03|+03|Antarctica/Syowa Etc/GMT-3\0"
    "E. Australia|AEST|AEST|Australia/Brisbane Australia/Lindeman\0"
    "E. Europe|EET|EEST|Europe/Chisinau\0"
    "E. South America|-03|-03|America/Sao_Paulo\0"
    "Easter Island|-06|-05|Pacific/Easter\0"
    "Eastern|EST|EDT|America/New_York America/Detroit America/Indiana/Petersburg America/Indi"
    "ana/Vincennes America/Indiana/Winamac America/Iqaluit America/Kentucky/Monticello Americ"
    "a/Louisville America/Nassau America/Toronto\0"
    "=Eastern Standard Time (Mexico)|EST|EST|America/Cancun\0"
    "Egypt|EET|EEST|Africa/Cairo\0"
    "Ekaterinburg|+05|+05|Asia/Yekaterinburg\0"
    "FLE|EET|EEST|Europe/Kiev Europe/Helsinki Europe/Mariehamn Europe/Riga Europe/Sofia Europ"
    "e/Tallinn Europe/Vilnius\0"
    "Fiji|+12|+12|Pacific/Fiji\0"
    "GMT|GMT|BST|Europe/London Europe/Guernsey Europe/Isle_of_Man Europe/Jersey\0"
    "GMT|WET|WEST|Atlantic/Canary Atlantic/Faeroe Atlantic/Madeira Europe/Lisbon\0"
    "GMT|GMT|IST|Europe/Dublin\0"
    "GTB|EET|EEST|Europe/Bucharest Asia/Famagusta Asia/Nicosia Europe/Athens\0"
    "Georgian|+04|+04|Asia/Tbilisi\0"
    "Greenland|-02|-01|America/Godthab\0"
    "Greenwich|GMT|GMT|Atlantic/Reykjavik Africa/Abidjan Africa/Accra Africa/Bamako Africa/Ba"
    "njul Africa/Bissau Africa/Conakry Africa/Dakar Africa/Freetown Africa/Lome Africa/Monrov"
    "ia Africa/Nouakchott Africa/Ouagadougou America/Danmarkshavn Atlantic/St_Helena\0"
    "Haiti|EST|EDT|America/Port-au-Prince\0"
    "Hawaiian|HST|HST|Pacific/Honolulu\0"
    "Hawaiian|-10|-10|Etc/GMT+10 Pacific/Rarotonga Pacific/Tahiti\0"
    "India|IST|IST|Asia/Calcutta\0"
    "Iran|+0330|+0330|Asia/Tehran\0"
    "Israel|IST|IDT|Asia/Jerusalem\0"
    "Jordan|+03|+03|Asia/Amman\0"
    "Kaliningrad|EET|EET|Europe/Kaliningrad\0"
    "Korea|KST|KST|Asia/Seoul\0"
    "Libya|EET|EET|Africa/Tripoli\0"
    "Line Islands|+14|+14|Pacific/Kiritimati Etc/GMT-14\0"
    "Lord Howe|+1030|+11|Australia/Lord_Howe\0"
    "Magadan|+11|+11|Asia/Magadan\0"
    "Magallanes|-03|-03|America/Punta_Arenas America/Coyhaique\0"
    "Manitoba|EST|EST|America/Winnipeg\0"
    "Marquesas|-0930|-0930|Pacific/Marquesas\0"
    "Mauritius|+04|+04|Indian/Mauritius Indian/Mahe Indian/Reunion\0"
    "Middle East|EET|EEST|Asia/Beirut\0"
    "Montevideo|-03|-03|America/Montevideo\0"
    "Morocco|+00|+00|Africa/Casablanca Africa/El_Aaiun\0"
    "Mountain|MST|MDT|America/Denver America/Boise America/Cambridge_Bay America/Ciudad_Juare"
    "z\0"
    "=Mountain Standard Time (Mexico)|MST|MST|America/Mazatlan\0"
    "Myanmar|+0630|+0630|Asia/Rangoon Indian/Cocos\0"
    "N. Central Asia|+07|+07|Asia/Novosibirsk\0"
    "Namibia|CAT|CAT|Africa/Windhoek\0"
    "Nepal|+0545|+0545|Asia/Katmandu\0"
    "New Zealand|NZST|NZDT|Pacific/Auckland Antarctica/McMurdo\0"
    "Newfoundland|NST|NDT|America/St_Johns\0"
    "Norfolk|+11|+12|Pacific/Norfolk\0"
    "North Asia East|+08|+08|Asia/Irkutsk\0"
    "North Asia|+07|+07|Asia/Krasnoyarsk Asia/Novokuznetsk\0"
    "North Korea|KST|KST|Asia/Pyongyang\0"
    "Omsk|+06|+06|Asia/Omsk\0"
    "Pacific SA|-04|-03|America/Santiago\0"
    "Pacific|PST|PDT|America/Los_Angeles\0"
    "=Pacific Standard Time (Mexico)|PST|PDT|America/Tijuana\0"
    "Pakistan|PKT|PKT|Asia/Karachi\0"
    "Paraguay|-03|-03|America/Asuncion\0"
    "Qyzylorda|+05|+05|Asia/Qyzylorda\0"
    "Romance|CET|CEST|Europe/Paris Africa/Ceuta Europe/Brussels Europe/Copenhagen Europe/Madr"
    "id\0"
    "=Russia Time Zone 10|+11|+11|Asia/Srednekolymsk\0"
    "=Russia Time Zone 11|+12|+12|Asia/Kamchatka Asia/Anadyr\0"
    "=Russia Time Zone 3|+04|+04|Europe/Samara\0"
    "Russian|MSK|MSK|Europe/Moscow Europe/Kirov Europe/Simferopol\0"
    "SA Eastern|-03|-03|America/Cayenne America/Belem America/Fortaleza America/Maceio Americ"
    "a/Paramaribo America/Recife America/Santarem Antarctica/Palmer Antarctica/Rothera Atlant"
    "ic/Stanley Etc/GMT+3\0"
    "SA Pacific|-05|-05|America/Bogota America/Eirunepe America/Guayaquil America/Lima Americ"
    "a/Rio_Branco Etc/GMT+5\0"
    "SA Pacific|EST|EST|America/Cayman America/Coral_Harbour America/Jamaica America/Panama\0"
    "SA Western|-04|-04|America/La_Paz America/Boa_Vista America/Guyana America/Manaus Americ"
    "a/Porto_Velho Etc/GMT+4\0"
    "SA Western|AST|AST|America/Anguilla America/Antigua America/Aruba America/Barbados Ameri"
    "ca/Blanc-Sablon America/Curacao America/Dominica America/Grenada America/Guadeloupe Amer"
    "ica/Kralendijk America/Lower_Princes America/Marigot America/Martinique America/Montserr"
    "at America/Port_of_Spain America/Puerto_Rico America/Santo_Domingo America/St_Barthelemy"
    " America/St_Kitts America/St_Lucia America/St_Thomas America/St_Vincent America/Tortola\0"
    "SE Asia|+07|+07|Asia/Bangkok Antarctica/Davis Asia/Phnom_Penh Asia/Saigon Asia/Vientiane"
    " Etc/GMT-7 Indian/Christmas\0"
    "SE Asia|WIB|WIB|Asia/Jakarta Asia/Pontianak\0"
    "Saint Pierre|-03|-02|America/Miquelon\0"
    "Sakhalin|+11|+11|Asia/Sakhalin\0"
    "Samoa|+13|+13|Pacific/Apia\0"
    "Sao Tome|GMT|GMT|Africa/Sao_Tome\0"
    "Saratov|+04|+04|Europe/Saratov\0"
    "Singapore|+08|+08|Asia/Singapore Asia/Brunei Asia/Kuala_Lumpur Asia/Kuching Etc/GMT-8\0"
    "Singapore|WITA|WITA|Asia/Makassar\0"
    "Singapore|PST|PST|Asia/Manila\0"
    "South Africa|SAST|SAST|Africa/Johannesburg Africa/Maseru Africa/Mbabane\0"
    "South Africa|CAT|CAT|Africa/Blantyre Africa/Bujumbura Africa/Gaborone Africa/Harare Afri"
    "ca/Kigali Africa/Lubumbashi Africa/Lusaka Africa/Maputo\0"
    "South Africa|+02|+02|Etc/GMT-2\0"
    "South Sudan|CAT|CAT|Africa/Juba\0"
    "Sri Lanka|+0530|+0530|Asia/Colombo\0"
    "Sudan|CAT|CAT|Africa/Khartoum\0"
    "Syria|+03|+03|Asia/Damascus\0"
    "Taipei|CST|CST|Asia/Taipei\0"
    "Tasmania|AEST|AEDT|Australia/Hobart Antarctica/Macquarie\0"
    "Tocantins|-03|-03|America/Araguaina\0"
    "Tokyo|JST|JST|Asia/Tokyo\0"
    "Tokyo|+09|+09|Asia/Dili Etc/GMT-9 Pacific/Palau\0"
    "Tokyo|WIT|WIT|Asia/Jayapura\0"
    "Tomsk|+07|+07|Asia/Tomsk\0"
    "Tonga|+13|+13|Pacific/Tongatapu\0"
    "Transbaikal|+09|+09|Asia/Chita\0"
    "Turkey|+03|+03|Europe/Istanbul\0"
    "Turks And Caicos|EST|EDT|America/Grand_Turk\0"
    "US Eastern|EST|EDT|America/Indianapolis America/Indiana/Marengo America/Indiana/Vevay\0"
    "US Mountain|MST|MST|America/Phoenix America/Creston America/Dawson_Creek America/Fort_Ne"
    "lson America/Hermosillo\0"
    "US Mountain|-07|-07|Etc/GMT+7\0"
    "=UTC|UTC|UTC|Etc/UTC\0"
    "=UTC|GMT|GMT|Etc/GMT\0"
    "=UTC+12|+12|+12|Etc/GMT-12 Pacific/Funafuti Pacific/Kwajalein Pacific/Majuro Pacific/Nau"
    "ru Pacific/Tarawa Pacific/Wake Pacific/Wallis\0"
    "=UTC+13|+13|+13|Etc/GMT-13 Pacific/Enderbury Pacific/Fakaofo\0"
    "=UTC-02|-02|-02|Etc/GMT+2 America/Noronha Atlantic/South_Georgia\0"
    "=UTC-08|-08|-08|Etc/GMT+8 Pacific/Pitcairn\0"
    "=UTC-09|-09|-09|Etc/GMT+9 Pacific/Gambier\0"
    "=UTC-11|-11|-11|Etc/GMT+11 Pacific/Niue\0"
    "=UTC-11|SST|SST|Pacific/Midway Pacific/Pago_Pago\0"
    "Ulaanbaatar|+08|+08|Asia/Ulaanbaatar\0"
    "Venezuela|-04|-04|America/Caracas\0"
    "Vladivostok|+10|+10|Asia/Vladivostok Asia/Ust-Nera\0"
    "Volgograd|MSK|MSK|Europe/Volgograd\0"
    "W. Australia|AWST|AWST|Australia/Perth\0"
    "W. Central Africa|WAT|WAT|Africa/Lagos Africa/Bangui Africa/Brazzaville Africa/Douala Af"
    "rica/Kinshasa Africa/Libreville Africa/Luanda Africa/Malabo Africa/Ndjamena Africa/Niame"
    "y Africa/Porto-Novo\0"
    "W. Central Africa|CET|CET|Africa/Algiers Africa/Tunis\0"
    "W. Central Africa|+01|+01|Etc/GMT-1\0"
    "W. Europe|CET|CEST|Europe/Berlin Arctic/Longyearbyen Europe/Amsterdam Europe/Andorra Eur"
    "ope/Busingen Europe/Gibraltar Europe/Luxembourg Europe/Malta Europe/Monaco Europe/Oslo E"
    "urope/Rome Europe/San_Marino Europe/Stockholm Europe/Vaduz Europe/Vatican Europe/Vienna "
    "Europe/Zurich\0"
    "W. Mongolia|+07|+07|Asia/Hovd\0"
    "West Asia|+05|+05|Asia/Tashkent Antarctica/Mawson Asia/Almaty Asia/Aqtau Asia/Aqtobe Asi"
    "a/Ashgabat Asia/Atyrau Asia/Dushanbe Asia/Oral Asia/Qostanay Asia/Samarkand Etc/GMT-5 In"
    "dian/Kerguelen Indian/Maldives\0"
    "West Bank|EET|EEST|Asia/Hebron Asia/Gaza\0"
    "West Pacific|+10|+10|Pacific/Port_Moresby Antarctica/DumontDUrville Etc/GMT-10 Pacific/T"
    "ruk\0"
    "West Pacific|ChST|ChST|Pacific/Guam Pacific/Saipan\0"
    "Yakutsk|+09|+09|Asia/Yakutsk Asia/Khandyga\0"
    "Yukon|MST|MST|America/Whitehorse America/Dawson\0";

// tzdata's other names for them (its links, 2026f): `NAME|OTHER NAMES`. CLDR
// keeps the name a zone had first, such as `Asia/Calcutta`.
static const char win_zone_links[] =
    "Africa/Asmera|Africa/Asmara\0Africa/Bamako|Africa/Timbuktu\0Africa/Cairo|Egypt\0Africa/T"
    "ripoli|Libya\0America/Adak|America/Atka US/Aleutian\0America/Anchorage|US/Alaska\0Americ"
    "a/Buenos_Aires|America/Argentina/Buenos_Aires\0America/Catamarca|America/Argentina/Catam"
    "arca America/Argentina/ComodRivadavia\0America/Chicago|CST6CDT US/Central\0America/Coral"
    "_Harbour|America/Atikokan\0America/Cordoba|America/Argentina/Cordoba America/Rosario\0Am"
    "erica/Denver|America/Shiprock MST7MDT Navajo US/Mountain\0America/Detroit|US/Michigan\0A"
    "merica/Edmonton|America/Yellowknife Canada/Mountain\0America/Godthab|America/Nuuk\0Ameri"
    "ca/Halifax|Canada/Atlantic\0America/Havana|Cuba\0America/Indiana/Knox|America/Knox_IN US"
    "/Indiana-Starke\0America/Indianapolis|America/Fort_Wayne America/Indiana/Indianapolis US"
    "/East-Indiana\0America/Iqaluit|America/Pangnirtung\0America/Jamaica|Jamaica\0America/Juj"
    "uy|America/Argentina/Jujuy\0America/Los_Angeles|PST8PDT US/Pacific\0America/Louisville|A"
    "merica/Kentucky/Louisville\0America/Manaus|Brazil/West\0America/Mazatlan|Mexico/BajaSur\0"
    "America/Mendoza|America/Argentina/Mendoza\0America/Mexico_City|Mexico/General\0America/N"
    "ew_York|EST5EDT US/Eastern\0America/Noronha|Brazil/DeNoronha\0America/Panama|EST\0Americ"
    "a/Phoenix|MST US/Arizona\0America/Regina|Canada/Saskatchewan\0America/Rio_Branco|America"
    "/Porto_Acre Brazil/Acre\0America/Santiago|Chile/Continental\0America/Sao_Paulo|Brazil/Ea"
    "st\0America/St_Johns|Canada/Newfoundland\0America/St_Thomas|America/Virgin\0America/Tiju"
    "ana|America/Ensenada America/Santa_Isabel Mexico/BajaNorte\0America/Toronto|America/Mont"
    "real America/Nipigon America/Thunder_Bay Canada/Eastern\0America/Vancouver|Canada/Pacifi"
    "c\0America/Whitehorse|Canada/Yukon\0America/Winnipeg|America/Rainy_River Canada/Central\0"
    "Antarctica/McMurdo|Antarctica/South_Pole\0Arctic/Longyearbyen|Atlantic/Jan_Mayen\0Asia/A"
    "shgabat|Asia/Ashkhabad\0Asia/Calcutta|Asia/Kolkata\0Asia/Dhaka|Asia/Dacca\0Asia/Hong_Kon"
    "g|Hongkong\0Asia/Jerusalem|Asia/Tel_Aviv Israel\0Asia/Katmandu|Asia/Kathmandu\0Asia/Maca"
    "u|Asia/Macao\0Asia/Makassar|Asia/Ujung_Pandang\0Asia/Nicosia|Europe/Nicosia\0Asia/Rangoo"
    "n|Asia/Yangon\0Asia/Saigon|Asia/Ho_Chi_Minh\0Asia/Seoul|ROK\0Asia/Shanghai|Asia/Chongqin"
    "g Asia/Chungking Asia/Harbin PRC\0Asia/Singapore|Singapore\0Asia/Taipei|ROC\0Asia/Tehran"
    "|Iran\0Asia/Thimphu|Asia/Thimbu\0Asia/Tokyo|Japan\0Asia/Ulaanbaatar|Asia/Choibalsan Asia"
    "/Ulan_Bator\0Asia/Urumqi|Asia/Kashgar\0Atlantic/Faeroe|Atlantic/Faroe\0Atlantic/Reykjavi"
    "k|Iceland\0Australia/Adelaide|Australia/South\0Australia/Brisbane|Australia/Queensland\0"
    "Australia/Broken_Hill|Australia/Yancowinna\0Australia/Darwin|Australia/North\0Australia/"
    "Hobart|Australia/Currie Australia/Tasmania\0Australia/Lord_Howe|Australia/LHI\0Australia"
    "/Melbourne|Australia/Victoria\0Australia/Perth|Australia/West\0Australia/Sydney|Australi"
    "a/ACT Australia/Canberra Australia/NSW\0Etc/GMT|Etc/GMT+0 Etc/GMT-0 Etc/GMT0 Etc/Greenwi"
    "ch GMT GMT+0 GMT-0 GMT0 Greenwich\0Etc/UTC|Etc/UCT Etc/Universal Etc/Zulu UCT UTC Univer"
    "sal Zulu\0Europe/Athens|EET\0Europe/Brussels|CET MET\0Europe/Chisinau|Europe/Tiraspol\0E"
    "urope/Dublin|Eire\0Europe/Istanbul|Asia/Istanbul Turkey\0Europe/Kiev|Europe/Kyiv Europe/"
    "Uzhgorod Europe/Zaporozhye\0Europe/Lisbon|Portugal WET\0Europe/London|Europe/Belfast GB "
    "GB-Eire\0Europe/Moscow|W-SU\0Europe/Warsaw|Poland\0Pacific/Auckland|NZ\0Pacific/Chatham|"
    "NZ-CHAT\0Pacific/Easter|Chile/EasterIsland\0Pacific/Enderbury|Pacific/Kanton\0Pacific/Ho"
    "nolulu|HST Pacific/Johnston US/Hawaii\0Pacific/Kwajalein|Kwajalein\0Pacific/Pago_Pago|Pa"
    "cific/Samoa US/Samoa\0Pacific/Ponape|Pacific/Pohnpei\0Pacific/Truk|Pacific/Chuuk Pacific"
    "/Yap\0";

// A line of `win_zones`, taken apart.
typedef struct WinZone {
  wchar_t key[128];  // the registry's name
  char std[16], dst[16];
  char iana[64];  // its first IANA name
} WinZone;

static void win_zone_part(char *out, size_t max, const char *from, const char *to) {
  size_t n = (size_t)(to - from) < max ? (size_t)(to - from) : max - 1;
  memcpy(out, from, n);
  out[n] = 0;
}

// Whether `name` is one of the names in `list`, which spaces separate.
static int win_zone_named(const char *list, const char *name) {
  size_t n = strlen(name);
  for (const char *p = list; p; p = strchr(p, ' ')) {
    if (*p == ' ') p++;
    if (!strncmp(p, name, n) && (p[n] == ' ' || !p[n])) return 1;
  }
  return 0;
}

// The line that lists the IANA name `iana`, or the first of the Windows
// zone `key`: whether there's one.
static int win_zone_find(WinZone *z, const char *iana, const wchar_t *key) {
  char first[64];
  if (iana && *iana)
    for (const char *line = win_zone_links; *line; line += strlen(line) + 1) {
      const char *a = strchr(line, '|');
      if (!win_zone_named(a + 1, iana)) continue;
      win_zone_part(first, sizeof first, line, a);
      iana = first;
      break;
    }
  for (const char *line = win_zones; *line; line += strlen(line) + 1) {
    const char *a = strchr(line, '|'), *b = strchr(a + 1, '|'), *c = strchr(b + 1, '|');
    char name[128];
    win_zone_part(name, sizeof name, *line == '=' ? line + 1 : line, a);
    if (*line != '=') strcat(name, " Standard Time");
    size_t i = 0;
    do z->key[i] = (unsigned char)name[i];
    while (name[i++]);
    int found = 0;
    if (key) {
      found = !_wcsicmp(z->key, key);
    } else {
      found = win_zone_named(c + 1, iana);
    }
    if (!found) continue;
    win_zone_part(z->std, sizeof z->std, a + 1, b);
    win_zone_part(z->dst, sizeof z->dst, b + 1, c);
    const char *end = strchr(c + 1, ' ');
    win_zone_part(z->iana, sizeof z->iana, c + 1, end ? end : c + strlen(c));
    return 1;
  }
  return 0;
}

// Days from 1970 to a date.
static int64_t win_days(int64_t y, int m, int d) {
  y -= m <= 2;
  int64_t era = (y >= 0 ? y : y - 399) / 400, yoe = y - era * 400;
  int64_t doy = (153 * (m + (m > 2 ? -3 : 9)) + 2) / 5 + d - 1;
  return era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468;
}

// When a zone's change comes in `year`, in seconds of local time: a date,
// or without a year the first, second, ... or (5) last of a weekday in a
// month.
static int64_t win_change_at(const SYSTEMTIME *t, int year) {
  int64_t day;
  if (t->wYear) {
    day = win_days(t->wYear, t->wMonth, t->wDay);
  } else {
    int64_t first = win_days(year, t->wMonth, 1);
    int64_t next = t->wMonth == 12 ? win_days(year + 1, 1, 1) : win_days(year, t->wMonth + 1, 1);
    // 1970-01-01 was a Thursday.
    day = first + (t->wDayOfWeek - (first + 4) % 7 + 7) % 7 + 7 * (t->wDay - 1);
    while (day >= next) day -= 7;
  }
  // 23:59:59.999 stands for midnight.
  return day * 86400 + t->wHour * 3600 + t->wMinute * 60 + t->wSecond + (t->wMilliseconds >= 500);
}

typedef struct WinZoneFile {
  int64_t at[512];
  unsigned char to[512];
  int changes;
  struct {
    int32_t offset;
    int dst;
  } kinds[64];
  int nkinds, now;
} WinZoneFile;

// From `at` on, the zone is `offset` seconds east of UTC.
static void win_zone_change(WinZoneFile *f, int64_t at, int32_t offset, int dst) {
  int k = 0;
  while (k < f->nkinds && (f->kinds[k].offset != offset || f->kinds[k].dst != dst)) k++;
  if (k == f->nkinds) {
    if (k == 64) return;
    f->kinds[k].offset = offset;
    f->kinds[k].dst = dst;
    f->nkinds++;
  }
  if (f->now == k) return;
  if (f->now >= 0 && f->changes < 512) {
    f->at[f->changes] = at;
    f->to[f->changes++] = (unsigned char)k;
  }
  f->now = k;
}

static void win_big_endian(Buf *b, int64_t v, int bytes) {
  while (bytes-- > 0) {
    char c = (char)((uint64_t)v >> (8 * bytes));
    buf_add(b, &c, 1);
  }
}

static void win_zone_header(Buf *b, int changes, int kinds, int chars) {
  static const char zero[15];
  buf_add(b, "TZif2", 5);
  buf_add(b, zero, 15);
  // UTC and standard-time marks, leap seconds: none.
  for (int i = 0; i < 3; i++) win_big_endian(b, 0, 4);
  win_big_endian(b, changes, 4);
  win_big_endian(b, kinds, 4);
  win_big_endian(b, chars, 4);
}

// The Windows zone `z` as a TZif file, its changes worked out from each
// year's rules through 2037, as the system files of other platforms have
// them: 0, or errno.
static int win_zone_file(Buf *b, const WinZone *z) {
  DYNAMIC_TIME_ZONE_INFORMATION d = {0};
  wcscpy(d.TimeZoneKeyName, z->key);
  WinZoneFile *f = calloc(1, sizeof *f);
  if (!f) out_of_memory();
  f->now = -1;
  for (int year = 1970; year <= 2037; year++) {
    TIME_ZONE_INFORMATION t;
    if (!GetTimeZoneInformationForYear((USHORT)year, &d, &t)) {
      free(f);
      return ENOENT;
    }
    int has_dst = t.StandardDate.wMonth && t.DaylightDate.wMonth;
    int32_t std = -60 * (int32_t)(t.Bias + (has_dst ? t.StandardBias : 0));
    int32_t dst = -60 * (int32_t)(t.Bias + t.DaylightBias);
    int64_t jan1 = win_days(year, 1, 1) * 86400;
    int32_t before = f->now < 0 ? std : f->kinds[f->now].offset;
    if (!has_dst) {
      win_zone_change(f, jan1 - before, std, 0);
      continue;
    }
    int64_t to_dst = win_change_at(&t.DaylightDate, year), to_std = win_change_at(&t.StandardDate, year);
    // The year begins in daylight time south of the equator.
    int summer = to_std < to_dst;
    win_zone_change(f, jan1 - before, summer ? dst : std, summer);
    if (summer) win_zone_change(f, to_std - dst, std, 0);
    win_zone_change(f, to_dst - std, dst, 1);
    if (!summer) win_zone_change(f, to_std - dst, std, 0);
  }
  int std_len = (int)strlen(z->std) + 1, dst_len = (int)strlen(z->dst) + 1;
  win_zone_header(b, 0, 0, 0);
  win_zone_header(b, f->changes, f->nkinds, std_len + dst_len);
  for (int i = 0; i < f->changes; i++) win_big_endian(b, f->at[i], 8);
  buf_add(b, (char *)f->to, (size_t)f->changes);
  for (int i = 0; i < f->nkinds; i++) {
    win_big_endian(b, f->kinds[i].offset, 4);
    win_big_endian(b, f->kinds[i].dst, 1);
    win_big_endian(b, f->kinds[i].dst ? std_len : 0, 1);
  }
  buf_add(b, z->std, (size_t)std_len);
  buf_add(b, z->dst, (size_t)dst_len);
  buf_add(b, "\n\n", 2);
  free(f);
  return 0;
}

// The machine's own zone.
static int win_zone_local(WinZone *z) {
  DYNAMIC_TIME_ZONE_INFORMATION d;
  return GetDynamicTimeZoneInformation(&d) != TIME_ZONE_ID_INVALID &&
         win_zone_find(z, 0, d.TimeZoneKeyName);
}
#endif

void rain_os_zone_data(RainArray *out, const RainStr *name) {
  Buf b = {0};
  int e;
#if RAIN_WINDOWS
  WinZone z;
  char *n = os_cstr(name);
  e = !n ? EINVAL
      : !(*n ? win_zone_find(&z, n, 0) : !os_local_zone_hidden() && win_zone_local(&z)) ? ENOENT
      : win_zone_file(&b, &z);
  free(n);
#else
  if (name->len == 0) {
    // A test's local zone is UTC.
    e = os_local_zone_hidden() ? ENOENT : os_read_all("/etc/localtime", &b);
  } else {
    char *n = os_cstr(name);
    e = ENOENT;
    int bad = !n || n[0] == '/' || strstr(n, "..") || strstr(n, "//") ||
              n[strlen(n) - 1] == '/';
    if (bad) e = EINVAL;
    static const char *dirs[] = {"/usr/share/zoneinfo/", "/usr/share/lib/zoneinfo/",
                                 "/usr/lib/locale/TZ/"};
    for (size_t i = 0; !bad && i < 3; i++) {
      char path[4096];
      snprintf(path, sizeof path, "%s%s", dirs[i], n);
      e = os_read_all(path, &b);
      if (!e) break;
    }
    free(n);
  }
#endif
  os_error_last = e;
  os_bytes(out, b.ptr, e ? 0 : b.len);
  buf_free(&b);
}

// Whether `TZ` holds a zone's name (`Europe/Berlin`, `UTC`, `Etc/GMT+5`):
// up to 255 letters, digits and `/_+-.`, not starting with `/` or holding
// `..`. Reading the time zone needs no `env` capability, so only a value of
// that shape is taken from the environment, and anything else is ignored
// as if unset (security review finding 28, 2026-11-02).
static int zone_name_ok(const char *tz) {
  size_t n = strlen(tz);
  if (n == 0 || n > 255 || tz[0] == '/' || strstr(tz, "..")) return 0;
  for (size_t i = 0; i < n; i++) {
    unsigned char c = (unsigned char)tz[i];
    if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') ||
          c == '/' || c == '_' || c == '+' || c == '-' || c == '.'))
      return 0;
  }
  return 1;
}

void rain_os_zone_name(RainStr *out) {
  env_read();
  const char *tz = getenv("TZ");
#if RAIN_TEST_WORLD
  if (test_world_env) tz = test_world_var("TZ");
#endif
  if (tz && *tz == ':') tz++;
  if (tz && zone_name_ok(tz)) {
    os_lossy(out, tz, strlen(tz));
    env_done();
    return;
  }
  env_done();
  out->ptr = 0;
  out->len = out->cap = 0;
  if (os_local_zone_hidden()) {
    os_lossy(out, "UTC", 3);
    return;
  }
#if RAIN_WINDOWS
  WinZone z;
  if (win_zone_local(&z)) os_lossy(out, z.iana, strlen(z.iana));
#else
  char buf[4096];
  ssize_t n = readlink("/etc/localtime", buf, sizeof buf - 1);
  if (n < 0) return;
  buf[n] = 0;
  const char *z = strstr(buf, "zoneinfo/");
  if (z) os_lossy(out, z + 9, strlen(z + 9));
#endif
}

// `Os.stack_low`: whether less than an eighth of the running fiber's stack
// is left.
#if RAIN_WASM
// The engine keeps the calls on a stack of its own, whose size it doesn't
// tell; running out of it is a trap, which ends the instance.
int32_t rain_os_stack_low(void) { return 0; }
#else
#if !defined(__APPLE__) && !RAIN_WINDOWS
extern int pthread_getattr_np(pthread_t thread, pthread_attr_t *attr);
#endif

// The lowest address of this thread's own stack, where its main fiber runs,
// and its size, asked once per thread.
static void thread_stack(char **low, size_t *size) {
  static _Thread_local char *known;
  static _Thread_local size_t known_size;
  if (!known_size) {
    known_size = 1;
#if RAIN_WINDOWS
    ULONG_PTR a, b;
    GetCurrentThreadStackLimits(&a, &b);
    known = (char *)a;
    known_size = (size_t)(b - a);
#elif defined(__APPLE__)
    known_size = pthread_get_stacksize_np(pthread_self());
    known = (char *)pthread_get_stackaddr_np(pthread_self()) - known_size;
#else
    pthread_attr_t a;
    if (pthread_getattr_np(pthread_self(), &a) == 0) {
      void *addr;
      size_t n;
      if (pthread_attr_getstack(&a, &addr, &n) == 0) known = addr, known_size = n;
      pthread_attr_destroy(&a);
    }
#endif
  }
  *low = known;
  *size = known_size;
}

int32_t rain_os_stack_low(void) {
  char *here = __builtin_frame_address(0), *low;
  size_t size;
#if !RAIN_ONE_THREAD
  if (cur && cur->mem) {
    low = cur->mem + GUARD_SIZE;
    size = STACK_SIZE;
  } else
#endif
    thread_stack(&low, &size);
  return low && here > low && (size_t)(here - low) < size / 8;
}
#endif

// The system splits a long write to a pipe, so without the lock the lines of
// several threads would cut each other.
static pthread_mutex_t err_lock = PTHREAD_MUTEX_INITIALIZER;

void rain_os_write_err(const RainStr *s) {
  pthread_mutex_lock(&err_lock);
  write_all(2, s->ptr, (size_t)s->len);
  pthread_mutex_unlock(&err_lock);
}

void rain_os_write_out(const RainStr *s) {
  pthread_mutex_lock(&out_lock);
  out_add(s->ptr, (size_t)s->len);
  pthread_mutex_unlock(&out_lock);
}

// `STDOUT.flush`: what `write_out` and `puts` buffered, written now.
void rain_os_flush_out(void) { out_flush(); }

void rain_os_read_line(RainStr *out) {
  out_flush();
  Buf b = {0};
  int got = 0;
  for (;;) {
    char c;
    ssize_t n = read(0, &c, 1);
    if (n < 0) {
      if (errno == EINTR) continue;
      os_error_last = errno;
      buf_free(&b);
      out->ptr = 0;
      out->len = out->cap = 0;
      return;
    }
    if (n == 0) break;
    got = 1;
    if (c == '\n') break;
    buf_add(&b, &c, 1);
  }
  if (!got) {
    os_error_last = -1;
    out->ptr = 0;
    out->len = out->cap = 0;
    return;
  }
  if (b.len && b.ptr[b.len - 1] == '\r') b.len--;
  os_error_last = 0;
  Buf t = {0};
  utf8_lossy(&t, (const unsigned char *)b.ptr, b.len, 1);
  buf_free(&b);
  buf_into(&t, out);
}

// `StdStream#tty?`: whether descriptor `fd` is a terminal.
int32_t rain_os_fd_tty(int64_t fd) {
#if RAIN_WASM
  (void)fd;
  return 0;
#elif RAIN_WINDOWS
  // Not `_isatty`, which is true for any device, `NUL` too.
  if (fd < 0 || fd > 0x7fffffff) return 0;
  DWORD mode;
  return GetConsoleMode((HANDLE)_get_osfhandle((int)fd), &mode) != 0;
#else
  if (fd < 0 || fd > 0x7fffffff) return 0;
  return isatty((int)fd) == 1;
#endif
}

#if !RAIN_ONE_THREAD
#include <termios.h>
// While `read_secret` waits, the terminal's settings from before it turned
// echo off, and the signal actions it replaced. A signal that would end the
// program (Ctrl-C, Ctrl-\, a hangup, `kill`) first puts the settings back,
// so echo never stays off after the program is gone.
static struct termios secret_saved;
static volatile sig_atomic_t secret_signal;
static const int secret_signals[] = {SIGINT, SIGQUIT, SIGTERM, SIGHUP};
#define SECRET_SIGNALS ((int)(sizeof secret_signals / sizeof secret_signals[0]))
static struct sigaction secret_old[SECRET_SIGNALS];

// Zeroes what was typed through a volatile pointer, so the optimizer can't
// drop it before the buffer is freed (as `Array#wipe!`).
static void secret_wipe(char *p, size_t n) {
  volatile char *v = p;
  while (n--) *v++ = 0;
}

// Puts the terminal back, then the signal's old action, and sends the
// signal again: it does what it would have done (by default, ends the
// program) once this handler returns. Only async-signal-safe calls.
static void secret_on_signal(int sig) {
  secret_signal = sig;
  tcsetattr(0, TCSANOW, &secret_saved);
  (void)!write(2, "\n", 1);
  for (int i = 0; i < SECRET_SIGNALS; i++)
    if (secret_signals[i] == sig) sigaction(sig, &secret_old[i], NULL);
  raise(sig);
}
#endif

#if RAIN_WINDOWS
static DWORD secret_mode;  // the console's, from before echo went off
static BOOL WINAPI secret_on_event(DWORD event) {
  (void)event;
  SetConsoleMode((HANDLE)_get_osfhandle(0), secret_mode);
  return FALSE;  // and on to what it does otherwise
}
#endif

// `STDIN.read_secret`: a line from standard input, a terminal, without
// showing what's typed (POSIX `getpass`, which is obsolete and fixed to
// /dev/tty). Echo goes off for this one read and always comes back: after
// the line, at the end of input, on an error, and on a signal (see
// `secret_on_signal`). The newline that ends it still shows (ECHONL).
// Not a terminal: "" with error ENOTTY. The end of input: "" with error -1.
// A signal the program catches: "" with error EINTR. Blocks the thread.
void rain_os_read_secret(RainStr *out) {
  out->ptr = 0;
  out->len = out->cap = 0;
#if RAIN_WASM
  os_error_last = ENOSYS;
#elif RAIN_WINDOWS
  out_flush();
  HANDLE h = win_handle(0);
  if (h == INVALID_HANDLE_VALUE || !GetConsoleMode(h, &secret_mode)) {
    os_error_last = ENOTTY;
    return;
  }
  // Ctrl-C ends the program: the console keeps its mode, so the handler
  // puts it back first.
  SetConsoleCtrlHandler(secret_on_event, TRUE);
  Buf b = {0};
  int err = 0, got = 0;
  if (!SetConsoleMode(h, (secret_mode & ~(DWORD)ENABLE_ECHO_INPUT) | ENABLE_LINE_INPUT |
                             ENABLE_PROCESSED_INPUT))
    err = (win_fail(), errno);
  while (!err) {
    char c;
    ssize_t n = win_read(0, &c, 1);
    if (n < 0) err = errno;
    if (n <= 0) break;
    got = 1;
    if (c == '\n') break;
    buf_add(&b, &c, 1);
  }
  SetConsoleMode(h, secret_mode);
  SetConsoleCtrlHandler(secret_on_event, FALSE);
  // The newline that ended it didn't show.
  (void)!win_write(2, "\n", 1);
  if (!err && got) {
    if (b.len && b.ptr[b.len - 1] == '\r') b.len--;
    Buf u = {0};
    utf8_lossy(&u, (const unsigned char *)b.ptr, b.len, 1);
    buf_into(&u, out);
  }
  if (b.ptr) SecureZeroMemory(b.ptr, b.len);
  buf_free(&b);
  os_error_last = err ? err : got ? 0 : -1;
#else
  out_flush();
  if (!isatty(0)) {
    os_error_last = ENOTTY;
    return;
  }
  static pthread_mutex_t secret_lock = PTHREAD_MUTEX_INITIALIZER;
  pthread_mutex_lock(&secret_lock);
  struct termios t;
  if (tcgetattr(0, &secret_saved) != 0) {
    os_error_last = errno;
    pthread_mutex_unlock(&secret_lock);
    return;
  }
  secret_signal = 0;
  // No SA_RESTART: a caught signal ends the read with EINTR.
  struct sigaction sa;
  memset(&sa, 0, sizeof sa);
  sa.sa_handler = secret_on_signal;
  sigemptyset(&sa.sa_mask);
  for (int i = 0; i < SECRET_SIGNALS; i++) {
    sigaction(secret_signals[i], NULL, &secret_old[i]);
    // A signal the program ignores stays ignored.
    if (secret_old[i].sa_handler != SIG_IGN) sigaction(secret_signals[i], &sa, NULL);
  }
  t = secret_saved;
  t.c_lflag &= ~(tcflag_t)(ECHO | ECHOE | ECHOK);
  t.c_lflag |= ECHONL;
  int set = tcsetattr(0, TCSAFLUSH, &t);
  int err = set == 0 ? 0 : errno;
  Buf b = {0};
  int got = 0, ended = 0;
  while (set == 0) {
    char c;
    ssize_t n = read(0, &c, 1);
    if (n < 0) {
      if (errno == EINTR && !secret_signal) continue;
      err = errno;
      break;
    }
    if (n == 0) break;
    got = 1;
    if (c == '\n') {
      ended = 1;
      break;
    }
    buf_add(&b, &c, 1);
  }
  if (!secret_signal) tcsetattr(0, TCSAFLUSH, &secret_saved);
  // ECHONL showed the newline that ended the line; end the prompt's line
  // otherwise too (Ctrl-D, an error).
  if (!ended && !secret_signal) (void)!write(2, "\n", 1);
  for (int i = 0; i < SECRET_SIGNALS; i++) sigaction(secret_signals[i], &secret_old[i], NULL);
  int caught = secret_signal;
  pthread_mutex_unlock(&secret_lock);
  if (err || caught) {
    // Wipe what was typed before letting it go.
    if (b.ptr) secret_wipe(b.ptr, b.len);
    buf_free(&b);
    os_error_last = caught ? EINTR : err;
    return;
  }
  if (!got) {
    buf_free(&b);
    os_error_last = -1;
    return;
  }
  if (b.len && b.ptr[b.len - 1] == '\r') b.len--;
  os_error_last = 0;
  Buf u = {0};
  utf8_lossy(&u, (const unsigned char *)b.ptr, b.len, 1);
  if (b.ptr) secret_wipe(b.ptr, b.len);
  buf_free(&b);
  buf_into(&u, out);
#endif
}

// The program's arguments, with invalid UTF-8 replaced by U+FFFD as for
// every other text from outside: a `String` is always valid UTF-8, which
// the decoders rely on (security review 2026-10-30: an argument ending in
// a lead byte made them read past the string).
void rain_os_args(RainArray *out) {
  RainArray a = {0};
  for (int i = 1; i < os_argc; i++) {
    rain_array_reserve(&a, (int64_t)sizeof(RainStr), 1);
    RainStr *slot = (RainStr *)(a.ptr + a.len * (int64_t)sizeof(RainStr));
    rain_str_from_c(slot, os_argv[i]);
    a.len++;
  }
  *out = a;
}

// The choices a property or fuzz case draws from (`Os.test_choices`), set
// by the test server for each case; none outside tests.
static int64_t *test_choices;
static int64_t test_choice_count;
// Inside a test case: `exit` is a failure (R0111), as in dev mode.
static int in_test;

void rain_os_test_choices(RainArray *out) {
  RainArray a = {0};
  if (test_choice_count > 0) {
    rain_array_reserve(&a, (int64_t)sizeof(int64_t), test_choice_count);
    memcpy(a.ptr, test_choices, (size_t)test_choice_count * sizeof(int64_t));
    a.len = test_choice_count;
  }
  *out = a;
}

void rain_os_exit(int64_t code) {
  if (in_test) {
    Panic p = {.code = "R0111"};
    char t[64];
    int k = snprintf(t, sizeof t, "the program called `exit(%lld)`", (long long)code);
    buf_add(&p.message, t, (size_t)k);
    panic_exit(&p);
  }
  out_flush();
  _exit((int)code);
}

int32_t rain_os_is_windows(void) { return RAIN_WINDOWS; }

#if RAIN_WINDOWS
int64_t rain_os_pid(void) { return (int64_t)GetCurrentProcessId(); }
// 0 where there's none to find. Windows doesn't keep it from being another
// program's once the parent has ended.
int64_t rain_os_ppid(void) {
  HANDLE h = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
  if (h == INVALID_HANDLE_VALUE) return 0;
  PROCESSENTRY32W e = {.dwSize = sizeof e};
  DWORD me = GetCurrentProcessId();
  int64_t parent = 0;
  for (BOOL ok = Process32FirstW(h, &e); ok && !parent; ok = Process32NextW(h, &e))
    if (e.th32ProcessID == me) parent = (int64_t)e.th32ParentProcessID;
  CloseHandle(h);
  return parent;
}
int64_t rain_os_cpu_count(void) {
  DWORD n = GetActiveProcessorCount(ALL_PROCESSOR_GROUPS);
  return n < 1 ? 1 : (int64_t)n;
}
void rain_os_executable_path(RainStr *out) {
  // A path is at most 32,767 UTF-16 units.
  static const DWORD max = 32768;
  wchar_t *w = malloc(max * sizeof *w);
  if (!w) out_of_memory();
  DWORD n = GetModuleFileNameW(0, w, max);
  char *p = n > 0 && n < max ? win_plain_path(w) : 0;
  free(w);
  os_error_last = p ? 0 : ENOENT;
  os_lossy(out, p ? p : "", p ? strlen(p) : 0);
  free(p);
}
void rain_os_hostname(RainStr *out) {
  wchar_t w[256];
  DWORD n = 256;
  char *p = GetComputerNameExW(ComputerNameDnsHostname, w, &n) ? win_utf8(w) : 0;
  os_error_last = p ? 0 : (win_fail(), errno);
  os_lossy(out, p ? p : "", p ? strlen(p) : 0);
  free(p);
}
#elif RAIN_WASM
// WASI has no processes to tell apart: every program is process 1, with
// no parent and no path of its own, on one thread.
int64_t rain_os_pid(void) { return 1; }
int64_t rain_os_ppid(void) { return 0; }
int64_t rain_os_cpu_count(void) { return 1; }
void rain_os_executable_path(RainStr *out) {
  os_error_last = ENOSYS;
  str_from(out, "", 0);
}
// E0910 rejects programs that ask.
void rain_os_hostname(RainStr *out) {
  os_error_last = ENOSYS;
  str_from(out, "", 0);
}
#else
int64_t rain_os_pid(void) { return (int64_t)getpid(); }
int64_t rain_os_ppid(void) { return (int64_t)getppid(); }
int64_t rain_os_cpu_count(void) {
  long n = sysconf(_SC_NPROCESSORS_ONLN);
  return n < 1 ? 1 : (int64_t)n;
}

// This program's absolute path with symlinks resolved, as the
// interpreter's `std::env::current_exe` and `realpath`.
void rain_os_executable_path(RainStr *out) {
  char raw[4096];
  raw[0] = 0;
#if defined(__APPLE__)
  extern int _NSGetExecutablePath(char *buf, uint32_t *size);
  uint32_t size = sizeof raw;
  if (_NSGetExecutablePath(raw, &size) != 0) raw[0] = 0;
#else
  ssize_t n = readlink("/proc/self/exe", raw, sizeof raw - 1);
  raw[n > 0 ? n : 0] = 0;
#endif
  char *r = raw[0] ? realpath(raw, 0) : 0;
  if (!r) {
    os_error_last = raw[0] ? errno : ENOENT;
    str_from(out, "", 0);
    return;
  }
  os_error_last = 0;
  os_lossy(out, r, strlen(r));
  free(r);
}

void rain_os_hostname(RainStr *out) {
  char name[256];
  if (gethostname(name, sizeof name - 1) != 0) {
    os_error_last = errno;
    str_from(out, "", 0);
    return;
  }
  name[sizeof name - 1] = 0;
  os_error_last = 0;
  os_lossy(out, name, strlen(name));
}
#endif
int64_t rain_os_error(void) { return os_error_last; }

// How many swaps `rain dev` has finished (`Os.dev_swaps`): it sends
// `swaps N` once an edit's code is all in (and after a rollback, so the
// count is today's, as in the interpreter). Always 0 elsewhere.
static int64_t dev_swaps;
int64_t rain_os_dev_swaps(void) { return __atomic_load_n(&dev_swaps, __ATOMIC_ACQUIRE); }

// `rain dev`'s latest check of the program's code, as JSON
// (`Os.dev_diagnostics`): `diagnostics LEN` and the bytes set it. A report
// with no diagnostics until then, and always elsewhere.
#define DEV_NO_DIAGNOSTICS \
  "{\"version\":1,\"diagnostics\":[],\"summary\":{\"errors\":0,\"warnings\":0,\"panics\":0}}"
#if RAIN_ONE_THREAD
void rain_os_dev_diagnostics(RainStr *out) {
  os_lossy(out, DEV_NO_DIAGNOSTICS, strlen(DEV_NO_DIAGNOSTICS));
}
#else
static pthread_mutex_t dev_diags_lock = PTHREAD_MUTEX_INITIALIZER;
static char *dev_diags;
static size_t dev_diags_len;
void rain_os_dev_diagnostics(RainStr *out) {
  pthread_mutex_lock(&dev_diags_lock);
  if (dev_diags) os_lossy(out, dev_diags, dev_diags_len);
  else os_lossy(out, DEV_NO_DIAGNOSTICS, strlen(DEV_NO_DIAGNOSTICS));
  pthread_mutex_unlock(&dev_diags_lock);
}
#endif

// ----- running programs (std/os/process.rn) -----

#if RAIN_ONE_THREAD
// WASI can't start programs; E0910 rejects code that would.
int64_t rain_os_process_run(const RainStr *cmd, const RainArray *args, const RainArray *env,
                            const RainStr *dir, const RainArray *input, int64_t flags) {
  (void)cmd, (void)args, (void)env, (void)dir, (void)input, (void)flags;
  return -ENOSYS;
}

void rain_os_process_output(RainArray *out, int64_t which) {
  (void)which;
  RainArray a = {0};
  *out = a;
  os_error_last = 0;
}

void rain_os_process_spawn(RainArray *out, const RainStr *cmd, const RainArray *args,
                           const RainArray *env, const RainStr *dir, const RainArray *stdio,
                           int64_t flags) {
  (void)cmd, (void)args, (void)env, (void)dir, (void)stdio, (void)flags;
  RainArray a = {0};
  *out = a;
  os_error_last = ENOSYS;
}
int64_t rain_os_process_put_back(int64_t fd, int64_t by) {
  (void)fd, (void)by;
  return -ENOSYS;
}
int64_t rain_os_process_exec(const RainStr *cmd, const RainArray *args, const RainArray *env,
                             const RainStr *dir, int64_t flags) {
  (void)cmd, (void)args, (void)env, (void)dir, (void)flags;
  return -ENOSYS;
}
int64_t rain_os_process_wait(int64_t pid, int32_t block) {
  (void)pid, (void)block;
  return -ENOSYS;
}
int64_t rain_os_process_exit_fd(int64_t pid) {
  (void)pid;
  return -ENOSYS;
}
int64_t rain_os_process_kill(int64_t pid, int64_t sig) {
  (void)pid, (void)sig;
  return -ENOSYS;
}
// WASI's descriptors are read as they come.
int32_t rain_os_fd_ready(int64_t fd) {
  (void)fd;
  return 1;
}
int32_t rain_os_fd_room(int64_t fd) {
  (void)fd;
  return 1;
}
void rain_os_pipe_read(RainArray *out, int64_t fd, int64_t max) {
  (void)fd, (void)max;
  RainArray a = {0};
  *out = a;
  os_error_last = ENOSYS;
}
int64_t rain_os_pipe_write(int64_t fd, const RainArray *data, int64_t offset) {
  (void)fd, (void)data, (void)offset;
  return -ENOSYS;
}
int64_t rain_os_pipe_close(int64_t fd) {
  (void)fd;
  return -ENOSYS;
}
// WASI has no signals; E0910 rejects code that would catch them.
int64_t rain_os_signal_watch(const RainArray *sigs) {
  (void)sigs;
  return -ENOSYS;
}
int64_t rain_os_signal_take(int64_t fd) {
  (void)fd;
  return -ENOSYS;
}
int64_t rain_os_signal_unwatch(int64_t fd) {
  (void)fd;
  return -ENOSYS;
}
// Linux's numbers, so `Signal::USR1` is the same everywhere but macOS.
int64_t rain_os_signal_number(int64_t which) { return which == 1 ? 10 : which == 2 ? 12 : -1; }
#else
#include <poll.h>
#include <spawn.h>
// glibc declares it only under `_GNU_SOURCE`; its value there (and musl's)
// since glibc 2.26.
#if defined(__linux__) && !defined(POSIX_SPAWN_SETSID)
#define POSIX_SPAWN_SETSID 0x80
#endif
extern char **environ;
#if !defined(__APPLE__)
int posix_spawn_file_actions_addchdir_np(posix_spawn_file_actions_t *, const char *);
#endif

// ----- catching signals (std/os/signal.rn) -----
//
// `Signal.watch` asks for a watcher: a descriptor that's readable while a
// caught signal waits, which a fiber waits on as on a socket
// (`Net.wait_readable`), so no Rain code runs in a signal handler and
// nothing in Rain is global. Each signal some watcher has stops taking its
// default action; when its last watcher goes, its old action comes back.
// Several watchers of one signal each get it.
//
// - macOS: each watcher is a kqueue with an EVFILT_SIGNAL filter per
//   signal, and the signal is set to SIG_IGN. kqueue records every attempt
//   to deliver a signal, even an ignored one, whichever thread it's aimed
//   at, so no handler runs, no system call is interrupted (EINTR), and the
//   threads' signal masks don't matter. Signals of one kind that arrive
//   before they're taken count as one (EV_CLEAR), as pending signals do.
// - Linux (unverified on this branch; written for glibc and musl): each
//   watcher is a pipe, and a handler (SA_RESTART) writes the signal's
//   number into every watching pipe; the self-pipe trick, as tokio's
//   signal-hook does. The handler runs on any thread that doesn't block
//   the signal (the host-name helpers block every signal; the program's
//   threads block none), only writes, and keeps errno. signalfd was the
//   other way: it needs the signal blocked in every thread, threads
//   started before the watch included, which a running program can't ask
//   of them. Calls a handler interrupts are retried (SA_RESTART, the
//   runtime's own EINTR loops: nanosleep, poll; and the scheduler, which
//   works out the time left and calls epoll_wait again).
//
// Children (Process.run, Process.start, Process.exec) start with every
// watched signal at its default action. Under `rain dev`, a snapshot's
// copy gives the signals back their old actions (it holds no watchers'
// files), and the process a rollback starts makes the watchers' files
// again at their numbers (kqueues aren't inherited by fork; pipes are
// remade too, so both systems do the same).
#define SIG_WATCHERS 64
#define SIG_TOP 32
typedef struct {
  int used;
  int fd;  // what the program waits on and reads
  int wfd; // Linux: the pipe's writing end, which the handler writes
  uint32_t mask;
} SigWatcher;
static SigWatcher sig_w[SIG_WATCHERS];
// How many watchers have each signal, and what it did before the first.
static int sig_count[SIG_TOP];
static struct sigaction sig_was[SIG_TOP];
static pthread_mutex_t sig_lock = PTHREAD_MUTEX_INITIALIZER;
#if !RAIN_KQUEUE
// Handlers running now: a watcher's pipe is closed only once none is.
static int sig_in_handler;
#endif

static int sig_catchable(int64_t s) {
  return s == SIGHUP || s == SIGINT || s == SIGQUIT || s == SIGALRM || s == SIGTERM ||
         s == SIGUSR1 || s == SIGUSR2 || s == SIGWINCH;
}

#if !RAIN_KQUEUE
static void sig_on_signal(int sig) {
  int e = errno;
  __atomic_add_fetch(&sig_in_handler, 1, __ATOMIC_SEQ_CST);
  unsigned char c = (unsigned char)sig;
  for (int i = 0; i < SIG_WATCHERS; i++) {
    uint32_t m = __atomic_load_n(&sig_w[i].mask, __ATOMIC_SEQ_CST);
    if (!(m & (1u << sig))) continue;
    int w = __atomic_load_n(&sig_w[i].wfd, __ATOMIC_SEQ_CST);
    // A full pipe has the signal waiting already.
    if (w >= 0) (void)!write(w, &c, 1);
  }
  __atomic_sub_fetch(&sig_in_handler, 1, __ATOMIC_SEQ_CST);
  errno = e;
}
#endif

// Catches `sig` (its first watcher), keeping its old action in `was`.
static void sig_catch(int sig, struct sigaction *was) {
  struct sigaction sa;
  memset(&sa, 0, sizeof sa);
  sigemptyset(&sa.sa_mask);
#if RAIN_KQUEUE
  sa.sa_handler = SIG_IGN;
#else
  sa.sa_handler = sig_on_signal;
  sa.sa_flags = SA_RESTART;
#endif
  sigaction(sig, &sa, was);
}

// The kernel's half of a watcher: a kqueue, or a pipe (non-blocking, both
// ends closed on exec). 0 or an error number.
static int sig_open(uint32_t mask, int *fd, int *wfd) {
#if RAIN_KQUEUE
  int kq = kqueue();
  if (kq < 0) return errno;
  fcntl(kq, F_SETFD, FD_CLOEXEC);
  struct kevent ch[SIG_TOP];
  int n = 0;
  for (int s = 1; s < SIG_TOP; s++)
    if (mask & (1u << s)) EV_SET(&ch[n++], s, EVFILT_SIGNAL, EV_ADD | EV_CLEAR, 0, 0, 0);
  if (kevent(kq, ch, n, 0, 0, 0) < 0) {
    int e = errno;
    close(kq);
    return e;
  }
  *fd = kq;
  *wfd = -1;
#else
  (void)mask;
  int p[2];
  if (pipe(p) < 0) return errno;
  for (int i = 0; i < 2; i++) {
    fcntl(p[i], F_SETFD, FD_CLOEXEC);
    fcntl(p[i], F_SETFL, fcntl(p[i], F_GETFL) | O_NONBLOCK);
  }
  *fd = p[0];
  *wfd = p[1];
#endif
  return 0;
}

int64_t rain_os_signal_watch(const RainArray *sigs) {
  const int64_t *s = (const int64_t *)sigs->ptr;
  uint32_t mask = 0;
  if (sigs->len == 0) return -EINVAL;
  for (int64_t i = 0; i < sigs->len; i++) {
    if (!sig_catchable(s[i])) return -EINVAL;
    mask |= 1u << s[i];
  }
  pthread_mutex_lock(&sig_lock);
  int slot = -1;
  for (int i = 0; i < SIG_WATCHERS && slot < 0; i++)
    if (!sig_w[i].used) slot = i;
  if (slot < 0) {
    pthread_mutex_unlock(&sig_lock);
    return -EMFILE;
  }
  int fd, wfd;
  int e = sig_open(mask, &fd, &wfd);
  if (e) {
    pthread_mutex_unlock(&sig_lock);
    return -(int64_t)e;
  }
  SigWatcher *w = &sig_w[slot];
  w->used = 1;
  w->fd = fd;
  __atomic_store_n(&w->wfd, wfd, __ATOMIC_SEQ_CST);
  // Published before the handler is installed, so a signal that comes
  // right after reaches the pipe.
  __atomic_store_n(&w->mask, mask, __ATOMIC_SEQ_CST);
  for (int sig = 1; sig < SIG_TOP; sig++)
    if ((mask & (1u << sig)) && sig_count[sig]++ == 0) sig_catch(sig, &sig_was[sig]);
  pthread_mutex_unlock(&sig_lock);
  return fd;
}

// The watcher whose descriptor is `fd`; with `sig_lock` held.
static SigWatcher *sig_find(int64_t fd) {
  for (int i = 0; i < SIG_WATCHERS; i++)
    if (sig_w[i].used && sig_w[i].fd == fd) return &sig_w[i];
  return 0;
}

int64_t rain_os_signal_take(int64_t fd) {
  pthread_mutex_lock(&sig_lock);
  int ok = fd >= 0 && sig_find(fd) != 0;
  pthread_mutex_unlock(&sig_lock);
  if (!ok) return -EBADF;
#if RAIN_KQUEUE
  struct kevent ev;
  struct timespec zero = {0, 0};
  int n;
  do n = kevent((int)fd, 0, 0, &ev, 1, &zero);
  while (n < 0 && errno == EINTR);
  if (n < 0) return -(int64_t)errno;
  return n == 0 ? 0 : (int64_t)ev.ident;
#else
  unsigned char c;
  ssize_t n;
  do n = read((int)fd, &c, 1);
  while (n < 0 && errno == EINTR);
  if (n == 1) return c;
  if (n == 0) return -EPIPE;
  if (errno == EAGAIN || errno == EWOULDBLOCK) {
    io_read_drained((int)fd);
    return 0;
  }
  return -(int64_t)errno;
#endif
}

static void sig_close(int fd) {
  if (fd < 0) return;
  claims_closing(fd);
  if (dev_close_dead(fd)) return;
#if !RAIN_KQUEUE
  fd_closing(fd);
#endif
  close(fd);
}

int64_t rain_os_signal_unwatch(int64_t fd) {
  pthread_mutex_lock(&sig_lock);
  SigWatcher *w = fd >= 0 ? sig_find(fd) : 0;
  if (!w) {
    pthread_mutex_unlock(&sig_lock);
    return -EBADF;
  }
  uint32_t mask = w->mask;
  __atomic_store_n(&w->mask, 0, __ATOMIC_SEQ_CST);
  for (int sig = 1; sig < SIG_TOP; sig++)
    if ((mask & (1u << sig)) && --sig_count[sig] == 0) sigaction(sig, &sig_was[sig], 0);
#if !RAIN_KQUEUE
  // A handler that saw the mask before it was cleared may still write.
  while (__atomic_load_n(&sig_in_handler, __ATOMIC_SEQ_CST)) sched_yield();
#endif
  int wfd = w->wfd;
  __atomic_store_n(&w->wfd, -1, __ATOMIC_SEQ_CST);
  sig_close(w->fd);
  sig_close(wfd);
  w->used = 0;
  w->fd = -1;
  pthread_mutex_unlock(&sig_lock);
  return 0;
}

int64_t rain_os_signal_number(int64_t which) {
  return which == 1 ? SIGUSR1 : which == 2 ? SIGUSR2 : -1;
}

// Adds the watched signals to a child's defaults (posix_spawn's
// POSIX_SPAWN_SETSIGDEF): a SIG_IGN here would be inherited.
static void sig_child_defaults(sigset_t *def) {
  pthread_mutex_lock(&sig_lock);
  for (int sig = 1; sig < SIG_TOP; sig++)
    if (sig_count[sig] > 0) sigaddset(def, sig);
  pthread_mutex_unlock(&sig_lock);
}

// Before `execve` (`set`), the watched signals get their old actions
// back, which the new program keeps; after it failed (`!set`), they're
// caught again.
static void sig_for_exec(int set) {
  pthread_mutex_lock(&sig_lock);
  for (int sig = 1; sig < SIG_TOP; sig++) {
    if (sig_count[sig] == 0) continue;
    if (set) sigaction(sig, &sig_was[sig], 0);
    else sig_catch(sig, 0);
  }
  pthread_mutex_unlock(&sig_lock);
}

// rain dev: a snapshot's copy holds none of the watchers' files and isn't
// the program, so its signals act as they did before any watcher.
static void sig_dormant(void) {
  for (int sig = 1; sig < SIG_TOP; sig++)
    if (sig_count[sig] > 0) sigaction(sig, &sig_was[sig], 0);
}

// rain dev: in the process a rollback starts (one thread), each watcher of
// the snapshot gets new files at its numbers, and its signals are caught
// again. A watcher whose files can't be made keeps /dev/null, so its
// `wait` fails (EBADF) rather than hanging.
static void sig_revive(void) {
  for (int i = 0; i < SIG_WATCHERS; i++) {
    SigWatcher *w = &sig_w[i];
    if (!w->used) continue;
    int fd, wfd;
    if (sig_open(w->mask, &fd, &wfd)) continue;
    if (dup2(fd, w->fd) >= 0) fcntl(w->fd, F_SETFD, FD_CLOEXEC);
    close(fd);
    if (wfd >= 0 && w->wfd >= 0) {
      if (dup2(wfd, w->wfd) >= 0) fcntl(w->wfd, F_SETFD, FD_CLOEXEC);
      close(wfd);
    }
  }
  for (int sig = 1; sig < SIG_TOP; sig++)
    if (sig_count[sig] > 0) sig_catch(sig, 0);
}

// What the last run captured, standard output then error. Plain `malloc`
// memory: it outlives the call, and any arena it was made in.
typedef struct {
  char *ptr;
  size_t len, cap;
} ProcBuf;
static _Thread_local ProcBuf process_out[2];

static void proc_add(ProcBuf *b, const char *s, size_t n) {
  if (b->len + n > b->cap) {
    size_t cap = b->cap ? b->cap * 2 : 4096;
    while (cap < b->len + n) cap *= 2;
    char *p = realloc(b->ptr, cap);
    if (!p) out_of_memory();
    b->ptr = p;
    b->cap = cap;
  }
  memcpy(b->ptr + b->len, s, n);
  b->len += n;
}

static void proc_clear(ProcBuf *b) {
  free(b->ptr);
  b->ptr = 0;
  b->len = b->cap = 0;
}

static void proc_cloexec(int fd) { fcntl(fd, F_SETFD, FD_CLOEXEC); }

// Held from before a child's pipes are made until it
// was started. macOS has no `pipe2`: a pipe is open to every child for the
// moment until `FD_CLOEXEC` is on it, and a child that another thread starts
// just then would keep it open, so that whoever reads to its end waits for
// that child too.
static pthread_mutex_t proc_start_lock = PTHREAD_MUTEX_INITIALIZER;

static void proc_free_list(char **v) {
  if (!v) return;
  for (char **p = v; *p; p++) free(*p);
  free(v);
}

// A child's environment: this process's unless `inherit` is 0, with each
// `NAME=value` of `env` set; `*bad` when one holds a NUL. It's copied while
// the environment is locked (see `env_lock`).
static char **child_env(const RainArray *env, int inherit, int *bad) {
  const RainStr *es = (const RainStr *)env->ptr;
  env_read();
  size_t have = 0;
  if (inherit)
    while (environ[have]) have++;
  char **envp = calloc(have + (size_t)env->len + 1, sizeof(char *));
  if (!envp) out_of_memory();
  size_t n = 0;
  for (size_t i = 0; i < have && !*bad; i++) {
    const char *eq = strchr(environ[i], '=');
    size_t k = eq ? (size_t)(eq - environ[i]) : strlen(environ[i]);
    int replaced = 0;
    for (int64_t j = 0; j < env->len && !replaced; j++)
      replaced = (size_t)es[j].len > k && !memcmp(es[j].ptr, environ[i], k) && es[j].ptr[k] == '=';
    if (!replaced && !(envp[n] = strdup(environ[i]))) out_of_memory();
    if (!replaced) n++;
  }
  env_done();
  for (int64_t j = 0; j < env->len && !*bad; j++) *bad = !(envp[n++] = os_cstr(&es[j]));
  return envp;
}

// Starts `argv` as posix_spawn does. A command without a `/` is looked for
// on the child's `PATH`, as dev mode does (Rust's `std::process`), not on
// this process's: `posix_spawnp` would use ours even when `env:` gives the
// child another (security review 2026-10-30). Without one there, it's this
// process's `PATH`, else `/usr/bin:/bin`. Only absolute folders are looked
// in: an empty entry (the current folder, for POSIX) or a relative one
// (`.`, `bin`) would run whatever program of that name the current folder
// holds, which may be one an attacker put there (Go's `exec.ErrDot`,
// CVE-2025-47906). They're skipped; a command with a `/` (`./tool`) is
// still run as given (2026-11-02).
static int spawn_on_child_path(pid_t *pid, char **argv, const posix_spawn_file_actions_t *fa,
                               const posix_spawnattr_t *attr, char **envp) {
  if (strchr(argv[0], '/')) return posix_spawnp(pid, argv[0], fa, attr, argv, envp);
  if (!argv[0][0]) return ENOENT;
  const char *path = 0;
  char *own = 0;
  for (size_t i = 0; envp[i]; i++)
    if (strncmp(envp[i], "PATH=", 5) == 0) path = envp[i] + 5;
  if (!path) {
    env_read();
    const char *p = getenv("PATH");
    own = strdup(p ? p : "/usr/bin:/bin");
    env_done();
    if (!own) out_of_memory();
    path = own;
  }
  int e = ENOENT;
  size_t cl = strlen(argv[0]);
  for (const char *d = path;; d++) {
    const char *end = strchr(d, ':');
    size_t dl = end ? (size_t)(end - d) : strlen(d);
    if (dl > 0 && d[0] == '/') {
      char *cand = malloc(dl + cl + 2);
      if (!cand) out_of_memory();
      memcpy(cand, d, dl);
      cand[dl] = '/';
      memcpy(cand + dl + 1, argv[0], cl + 1);
      if (access(cand, X_OK) == 0) e = posix_spawn(pid, cand, fa, attr, argv, envp);
      free(cand);
      if (e != ENOENT) break;
    }
    if (!end) break;
    d = end;
  }
  free(own);
  return e;
}

// Runs a program to completion: `input` goes to its standard input, which
// then closes; flag 1 captures its standard output and flag 2 its standard
// error (otherwise they're this process's). Its exit status, 128 plus the
// signal's number if a signal ended it, or a negative error number if it
// couldn't start. The same as the interpreter's (interpreter-final:crates/interp/src/sys.rs).
int64_t rain_os_process_run(const RainStr *cmd, const RainArray *args, const RainArray *env,
                            const RainStr *dir, const RainArray *input, int64_t flags) {
#if RAIN_TEST_WORLD
  if (test_world_files) mem_refuse("run a program");
#endif
  proc_clear(&process_out[0]);
  proc_clear(&process_out[1]);
  // Output so far shows before the program writes.
  out_flush();
  const RainStr *as = (const RainStr *)args->ptr;
  char **argv = calloc((size_t)args->len + 2, sizeof(char *));
  char **envp = 0;
  char *cwd = 0;
  if (!argv) out_of_memory();
  int bad = !(argv[0] = os_cstr(cmd));
  for (int64_t i = 0; i < args->len && !bad; i++) bad = !(argv[i + 1] = os_cstr(&as[i]));
  // The environment: this process's, with each `NAME=value` given set.
  envp = child_env(env, 1, &bad);
  if (!bad && dir->len) bad = !(cwd = os_cstr(dir));
  if (bad) {
    proc_free_list(argv);
    proc_free_list(envp);
    free(cwd);
    return -EINVAL;
  }
  int in[2] = {-1, -1}, out[2] = {-1, -1}, err[2] = {-1, -1};
  int capture_out = (flags & 1) != 0, capture_err = (flags & 2) != 0;
  pthread_mutex_lock(&proc_start_lock);
  if (pipe(in) < 0 || (capture_out && pipe(out) < 0) || (capture_err && pipe(err) < 0)) {
    int e = errno;
    // The pipes made before the one that failed (out of descriptors).
    int made[] = {in[0], in[1], out[0], out[1], err[0], err[1]};
    for (int i = 0; i < 6; i++)
      if (made[i] >= 0) close(made[i]);
    pthread_mutex_unlock(&proc_start_lock);
    proc_free_list(argv);
    proc_free_list(envp);
    free(cwd);
    return -(int64_t)e;
  }
  int ends[] = {in[0], in[1], out[0], out[1], err[0], err[1]};
  for (int i = 0; i < 6; i++)
    if (ends[i] >= 0) proc_cloexec(ends[i]);
  posix_spawn_file_actions_t fa;
  posix_spawn_file_actions_init(&fa);
  posix_spawn_file_actions_adddup2(&fa, in[0], 0);
  if (capture_out) posix_spawn_file_actions_adddup2(&fa, out[1], 1);
  if (capture_err) posix_spawn_file_actions_adddup2(&fa, err[1], 2);
  if (cwd) posix_spawn_file_actions_addchdir_np(&fa, cwd);
  // As Rust's `std::process` (the interpreter's): `SIGPIPE`, which Rain
  // programs ignore, goes back to its default, and no signal is blocked.
  posix_spawnattr_t attr;
  posix_spawnattr_init(&attr);
  sigset_t def, none;
  sigemptyset(&def);
  sigaddset(&def, SIGPIPE);
  sig_child_defaults(&def);
  sigemptyset(&none);
  posix_spawnattr_setsigdefault(&attr, &def);
  posix_spawnattr_setsigmask(&attr, &none);
  posix_spawnattr_setflags(&attr, POSIX_SPAWN_SETSIGDEF | POSIX_SPAWN_SETSIGMASK);
  pid_t pid;
  int e = spawn_on_child_path(&pid, argv, &fa, &attr, envp);
  pthread_mutex_unlock(&proc_start_lock);
  posix_spawnattr_destroy(&attr);
  posix_spawn_file_actions_destroy(&fa);
  proc_free_list(argv);
  proc_free_list(envp);
  free(cwd);
  close(in[0]);
  if (capture_out) close(out[1]);
  if (capture_err) close(err[1]);
  if (e) {
    close(in[1]);
    if (capture_out) close(out[0]);
    if (capture_err) close(err[0]);
    return -(int64_t)e;
  }
  // Feed the input while reading what it writes, so neither side waits on
  // the other with a full pipe.
  int fds[3] = {in[1], capture_out ? out[0] : -1, capture_err ? err[0] : -1};
  const char *ip = input->ptr;
  size_t left = (size_t)input->len;
  if (!left) {
    close(fds[0]);
    fds[0] = -1;
  } else {
    fcntl(fds[0], F_SETFL, fcntl(fds[0], F_GETFL) | O_NONBLOCK);
  }
  char chunk[65536];
  while (fds[0] >= 0 || fds[1] >= 0 || fds[2] >= 0) {
    struct pollfd pf[3];
    int which[3], np = 0;
    for (int i = 0; i < 3; i++) {
      if (fds[i] < 0) continue;
      pf[np].fd = fds[i];
      pf[np].events = i == 0 ? POLLOUT : POLLIN;
      pf[np].revents = 0;
      which[np++] = i;
    }
    if (poll(pf, (nfds_t)np, -1) < 0) {
      if (errno == EINTR) continue;
      break;
    }
    for (int k = 0; k < np; k++) {
      int i = which[k];
      if (!pf[k].revents) continue;
      if (i == 0) {
        ssize_t w = write(fds[0], ip, left);
        if (w > 0) {
          ip += w;
          left -= (size_t)w;
        }
        if (!left || (w < 0 && errno != EAGAIN && errno != EINTR)) {
          close(fds[0]);
          fds[0] = -1;
        }
      } else {
        ssize_t r = read(fds[i], chunk, sizeof chunk);
        if (r > 0) {
          proc_add(&process_out[i - 1], chunk, (size_t)r);
        } else if (r == 0 || (errno != EAGAIN && errno != EINTR)) {
          close(fds[i]);
          fds[i] = -1;
        }
      }
    }
  }
  for (int i = 0; i < 3; i++)
    if (fds[i] >= 0) close(fds[i]);
  int st = 0;
  while (waitpid(pid, &st, 0) < 0 && errno == EINTR) {
  }
  if (WIFEXITED(st)) return WEXITSTATUS(st);
  if (WIFSIGNALED(st)) return 128 + WTERMSIG(st);
  return 0;
}

// What the last `rain_os_process_run` captured (0: standard output, 1:
// standard error), handed over once.
void rain_os_process_output(RainArray *out, int64_t which) {
  ProcBuf *b = &process_out[which ? 1 : 0];
  os_bytes(out, b->ptr, b->len);
  proc_clear(b);
  os_error_last = 0;
}

// Starts a program and returns at once (`Os.process_spawn`): `[pid,
// input, output, error]`, each stream's descriptor this side of its pipe
// (non-blocking, closed on exec) or -1. `stdio` says, for standard input,
// output and error, -1 a pipe, -2 this process's, -3 the null device, or a
// descriptor to give the child. Flag 1 gives the child a session of its
// own, flag 2 starts it with only `env` as its environment. The same as
// the interpreter's (interpreter-final:crates/interp/src/sys.rs), which uses Rust's
// `std::process`: so the child starts with `SIGPIPE` back to its default
// and no signals blocked, as Rust does.
// Moves a file about to be given to a child back by what was read ahead of
// it. A call of its own and not `rain_os_fd_seek`, so that it needs `exec`
// and starting a program doesn't need `fs.read`.
int64_t rain_os_process_put_back(int64_t fd, int64_t by) {
  int64_t r = by > 0 ? rain_os_fd_seek(fd, -by, 1) : -EINVAL;
  return r < 0 ? r : 0;
}

void rain_os_process_spawn(RainArray *out, const RainStr *cmd, const RainArray *args,
                           const RainArray *env, const RainStr *dir, const RainArray *stdio,
                           int64_t flags) {
#if RAIN_TEST_WORLD
  if (test_world_files) mem_refuse("run a program");
#endif
  RainArray res = {0};
  *out = res;
  out_flush();
  const RainStr *as = (const RainStr *)args->ptr;
  const int64_t *how = (const int64_t *)stdio->ptr;
  char **argv = calloc((size_t)args->len + 2, sizeof(char *));
  if (!argv) out_of_memory();
  int bad = !(argv[0] = os_cstr(cmd));
  for (int64_t i = 0; i < args->len && !bad; i++) bad = !(argv[i + 1] = os_cstr(&as[i]));
  char **envp = child_env(env, !(flags & 2), &bad);
  char *cwd = 0;
  if (!bad && dir->len) bad = !(cwd = os_cstr(dir));
  int ends[3][2] = {{-1, -1}, {-1, -1}, {-1, -1}};
  int e = bad || stdio->len < 3 ? EINVAL : 0;
  pthread_mutex_lock(&proc_start_lock);
  for (int i = 0; i < 3 && !e; i++) {
    if (how[i] != -1) continue;
    if (pipe(ends[i]) < 0) e = errno;
    else proc_cloexec(ends[i][0]), proc_cloexec(ends[i][1]);
  }
  pid_t pid = 0;
  if (!e) {
    posix_spawn_file_actions_t fa;
    posix_spawn_file_actions_init(&fa);
    for (int i = 0; i < 3; i++) {
      if (how[i] == -1) posix_spawn_file_actions_adddup2(&fa, ends[i][i == 0 ? 0 : 1], i);
      else if (how[i] == -3) posix_spawn_file_actions_addopen(&fa, i, "/dev/null", i == 0 ? O_RDONLY : O_WRONLY, 0);
      else if (how[i] >= 0) posix_spawn_file_actions_adddup2(&fa, (int)how[i], i);
    }
    if (cwd) posix_spawn_file_actions_addchdir_np(&fa, cwd);
    posix_spawnattr_t attr;
    posix_spawnattr_init(&attr);
    sigset_t def, none;
    sigemptyset(&def);
    sigaddset(&def, SIGPIPE);
    sig_child_defaults(&def);
    sigemptyset(&none);
    posix_spawnattr_setsigdefault(&attr, &def);
    posix_spawnattr_setsigmask(&attr, &none);
    short sf = POSIX_SPAWN_SETSIGDEF | POSIX_SPAWN_SETSIGMASK;
    if (flags & 1) {
#ifdef POSIX_SPAWN_SETSID
      sf |= POSIX_SPAWN_SETSID;
#else
      e = ENOSYS;
#endif
    }
    posix_spawnattr_setflags(&attr, sf);
    if (!e) e = spawn_on_child_path(&pid, argv, &fa, &attr, envp);
    posix_spawnattr_destroy(&attr);
    posix_spawn_file_actions_destroy(&fa);
  }
  pthread_mutex_unlock(&proc_start_lock);
  proc_free_list(argv);
  proc_free_list(envp);
  free(cwd);
  // The child's ends are the child's now; ours become non-blocking.
  int64_t mine[3] = {-1, -1, -1};
  for (int i = 0; i < 3; i++) {
    if (ends[i][0] < 0) continue;
    int child = ends[i][i == 0 ? 0 : 1], ours = ends[i][i == 0 ? 1 : 0];
    close(child);
    if (e) {
      close(ours);
      continue;
    }
    fcntl(ours, F_SETFL, fcntl(ours, F_GETFL) | O_NONBLOCK);
    mine[i] = ours;
  }
  os_error_last = e;
  if (e) return;
  os_push_int(&res, (int64_t)pid);
  for (int i = 0; i < 3; i++) os_push_int(&res, mine[i]);
  *out = res;
}

// `execve` of `argv[0]`, looked for as `execvp` does when it has no `/`:
// on the new environment's `PATH`, else on this process's (as
// `posix_spawnp` does for `rain_os_process_spawn`), else on
// `/usr/bin:/bin`. Only absolute folders are looked in, for the reason
// `spawn_on_child_path` gives. Returns the error
// number if no candidate ran: `EACCES` if one was found but couldn't be
// run, `ENOENT` if none was found, or the first other error.
static int exec_on_path(char **argv, char **envp) {
  if (strchr(argv[0], '/')) {
    execve(argv[0], argv, envp);
    return errno;
  }
  if (!argv[0][0]) return ENOENT;
  const char *path = 0;
  for (size_t i = 0; envp[i]; i++)
    if (strncmp(envp[i], "PATH=", 5) == 0) path = envp[i] + 5;
  if (!path) path = getenv("PATH");
  if (!path) path = "/usr/bin:/bin";
  int denied = 0;
  size_t cl = strlen(argv[0]);
  for (const char *d = path;; d++) {
    const char *end = strchr(d, ':');
    size_t dl = end ? (size_t)(end - d) : strlen(d);
    if (dl > 0 && d[0] == '/') {
      char *cand = malloc(dl + cl + 2);
      if (!cand) out_of_memory();
      memcpy(cand, d, dl);
      cand[dl] = '/';
      memcpy(cand + dl + 1, argv[0], cl + 1);
      execve(cand, argv, envp);
      int e = errno;
      free(cand);
      if (e == EACCES) denied = 1;
      else if (e != ENOENT && e != ENOTDIR) return e;
    }
    if (!end) break;
    d = end;
  }
  return denied ? EACCES : ENOENT;
}

// Replaces this process with a program (`Os.process_exec`, for
// `Process.exec`): `execve` of `cmd` with `args`, this process's
// environment with each `NAME=value` in `env` set (only `env` with flag
// 2), in `dir` unless that's "". Output so far is flushed first. The
// program starts with `SIGPIPE` at its default and no signals blocked, as
// children of `rain_os_process_spawn` do (an ignored signal stays ignored
// across `execve`). Returns only if it couldn't run: a negative error
// number, with the folder, `SIGPIPE` and the signal mask as they were.
// Other threads keep running until `execve` succeeds, and see the new
// folder meanwhile.
int64_t rain_os_process_exec(const RainStr *cmd, const RainArray *args, const RainArray *env,
                             const RainStr *dir, int64_t flags) {
#if RAIN_TEST_WORLD
  if (test_world_files) mem_refuse("run a program");
#endif
  out_flush();
  const RainStr *as = (const RainStr *)args->ptr;
  const RainStr *es = (const RainStr *)env->ptr;
  char **argv = calloc((size_t)args->len + 2, sizeof(char *));
  if (!argv) out_of_memory();
  int bad = !(argv[0] = os_cstr(cmd));
  for (int64_t i = 0; i < args->len && !bad; i++) bad = !(argv[i + 1] = os_cstr(&as[i]));
  size_t have = 0;
  if (!(flags & 2))
    while (environ[have]) have++;
  char **envp = calloc(have + (size_t)env->len + 1, sizeof(char *));
  if (!envp) out_of_memory();
  size_t n = 0;
  for (size_t i = 0; i < have && !bad; i++) {
    const char *eq = strchr(environ[i], '=');
    size_t k = eq ? (size_t)(eq - environ[i]) : strlen(environ[i]);
    int replaced = 0;
    for (int64_t j = 0; j < env->len && !replaced; j++)
      replaced = (size_t)es[j].len > k && !memcmp(es[j].ptr, environ[i], k) && es[j].ptr[k] == '=';
    if (!replaced) envp[n++] = strdup(environ[i]);
  }
  for (int64_t j = 0; j < env->len && !bad; j++) bad = !(envp[n++] = os_cstr(&es[j]));
  char *cwd = 0;
  if (!bad && dir->len) bad = !(cwd = os_cstr(dir));
  int e = bad ? EINVAL : 0;
  // Where to come back to if it fails.
  int here = -1;
  if (!e && cwd) {
    here = open(".", O_RDONLY | O_CLOEXEC);
    if (here < 0) e = errno;
    else if (chdir(cwd) != 0) e = errno;
  }
  if (!e) {
    struct sigaction dfl, pipe_was;
    memset(&dfl, 0, sizeof dfl);
    dfl.sa_handler = SIG_DFL;
    sigemptyset(&dfl.sa_mask);
    sigset_t none, mask_was;
    sigemptyset(&none);
    sigaction(SIGPIPE, &dfl, &pipe_was);
    sig_for_exec(1);
    pthread_sigmask(SIG_SETMASK, &none, &mask_was);
    e = exec_on_path(argv, envp);
    pthread_sigmask(SIG_SETMASK, &mask_was, 0);
    sig_for_exec(0);
    sigaction(SIGPIPE, &pipe_was, 0);
  }
  if (here >= 0) {
    (void)!fchdir(here);
    close(here);
  }
  proc_free_list(argv);
  proc_free_list(envp);
  free(cwd);
  return -(int64_t)e;
}

// The child's exit status, 256 plus a signal's number, -1 while it runs
// (unless `block`), or -errno.
int64_t rain_os_process_wait(int64_t pid, int32_t block) {
  int st = 0;
  pid_t r;
  while ((r = waitpid((pid_t)pid, &st, block ? 0 : WNOHANG)) < 0 && errno == EINTR) {
  }
  if (r == 0) return -1;
  if (r < 0) return -(int64_t)errno;
  if (WIFEXITED(st)) return WEXITSTATUS(st);
  if (WIFSIGNALED(st)) return 256 + WTERMSIG(st);
  return 0;
}

// A descriptor that becomes readable when the child ends: a kqueue
// watching it (macOS), a pidfd (Linux); or -errno.
int64_t rain_os_process_exit_fd(int64_t pid) {
#if RAIN_KQUEUE
  int kq = kqueue();
  if (kq < 0) return -(int64_t)errno;
  proc_cloexec(kq);
  struct kevent ev;
  EV_SET(&ev, (uintptr_t)pid, EVFILT_PROC, EV_ADD | EV_ONESHOT, NOTE_EXIT, 0, 0);
  if (kevent(kq, &ev, 1, 0, 0, 0) < 0) {
    int e = errno;
    close(kq);
    return -(int64_t)e;
  }
  return kq;
#elif defined(SYS_pidfd_open)
  long fd = syscall(SYS_pidfd_open, (pid_t)pid, 0);
  return fd < 0 ? -(int64_t)errno : (int64_t)fd;
#else
  (void)pid;
  return -ENOSYS;
#endif
}

int64_t rain_os_process_kill(int64_t pid, int64_t sig) { return OS_STATUS(kill((pid_t)pid, (int)sig)); }

// Whether `fd` is ready for `events` (POLLIN or POLLOUT), without waiting.
static int32_t fd_ready_for(int64_t fd, short events) {
  if (fd < 0 || fd > 0x7fffffff) return 1;
  struct pollfd p = {.fd = (int)fd, .events = events};
  int r;
  do {
    r = poll(&p, 1, 0);
  } while (r < 0 && errno == EINTR);
#if defined(__APPLE__)
  // `poll` doesn't take a device such as /dev/tty here, but `select` does.
  if (r > 0 && (p.revents & POLLNVAL) && fd < FD_SETSIZE) {
    do {
      fd_set set;
      FD_ZERO(&set);
      FD_SET((int)fd, &set);
      struct timeval now = {0};
      int out = events == POLLOUT;
      r = select((int)fd + 1, out ? 0 : &set, out ? &set : 0, 0, &now);
    } while (r < 0 && errno == EINTR);
  }
#endif
  return r != 0;
}

// Whether a read on `fd` wouldn't wait: something to read, the end, an
// error, or a regular file (always ready to poll). Lets a fiber reading a
// blocking descriptor (standard input) wait through the poller first.
int32_t rain_os_fd_ready(int64_t fd) { return fd_ready_for(fd, POLLIN); }

// Whether a write of up to 512 bytes on `fd` wouldn't wait: a pipe says it
// can be written to only with room for PIPE_BUF, which is never less.
int32_t rain_os_fd_room(int64_t fd) { return fd_ready_for(fd, POLLOUT); }

// A read that doesn't wait: the bytes (none at the end) with error 0, or
// none with error -2 when nothing has come yet.
void rain_os_pipe_read(RainArray *out, int64_t fd, int64_t max) {
  if (dev_dead_fd(fd)) fd = -1;
  if (max < 0) max = 0;
  if (max > (1 << 30)) max = 1 << 30;
  char *buf = malloc((size_t)max + 1);
  if (!buf) out_of_memory();
  ssize_t n;
  do {
    n = read((int)fd, buf, (size_t)max);
  } while (n < 0 && errno == EINTR);
  os_error_last = n >= 0 ? 0 : errno == EAGAIN ? -2 : errno;
  os_bytes(out, buf, n < 0 ? 0 : (size_t)n);
  free(buf);
}

// A write that doesn't wait, from byte `offset`: how many it wrote (0 if
// the pipe is full), or -errno.
int64_t rain_os_pipe_write(int64_t fd, const RainArray *data, int64_t offset) {
  if (dev_dead_fd(fd)) fd = -1;
  if (offset < 0) offset = 0;
  if (offset > data->len) offset = data->len;
  ssize_t n;
  do {
    n = write((int)fd, (const char *)data->ptr + offset, (size_t)(data->len - offset));
  } while (n < 0 && errno == EINTR);
  if (n >= 0) return n;
  return errno == EAGAIN ? 0 : -(int64_t)errno;
}

int64_t rain_os_pipe_close(int64_t fd) {
  claims_closing(fd);
  if (dev_close_dead(fd)) return 0;
#if !RAIN_KQUEUE
  // Pipes and a child's pidfd are waited on as sockets are (Net.wait_*),
  // so epoll has them registered: closing one bumps its generation as
  // rain_net_close does, or a socket that reuses the number would never be
  // registered and its waits would never wake.
  if (fd >= 0) fd_closing((int)fd);
#endif
  return OS_STATUS(close((int)fd));
}
#endif


void rain_os_error_message(RainStr *out, int64_t e) {
  const char *m = e == -1 ? "end of file" : strerror((int)e);
  str_from(out, m, strlen(m));
}

int64_t rain_os_error_kind(int64_t e) {
  switch ((int)e) {
  case ENOENT: return 1;
  case EACCES: case EPERM: return 2;
  case EEXIST: return 3;
  case ENOTDIR: return 4;
  case EISDIR: return 5;
  case ENOTEMPTY: return 6;
  case EINVAL: case ENAMETOOLONG: return 7;
  case EROFS: return 8;
  case ENOSPC: return 9;
  case EBUSY: return 10;
  case EXDEV: return 11;
  case ELOOP: return 12;
  case -1: return 13;
  case ETIMEDOUT: return 14;
  default: return 0;
  }
}

// ----- TLS callbacks (std/tls) -----
//
// OpenSSL calls these during a handshake. Rain can't be called from C, so
// they decide nothing in Rain: `pause` is a certificate callback that stops
// the handshake (SSL_ERROR_WANT_X509_LOOKUP), so std/tls can run the
// server-name proc in Rain and resume it, and `alpn` picks the first of the
// server's protocols the client offers. Neither calls OpenSSL, so the
// runtime doesn't link it. The interpreter had the same two functions
// (interpreter-final:crates/interp/src/ffi.rs, `builtin`).

static int tls_pause(void *ssl, void *arg) {
  (void)ssl;
  (void)arg;
  return -1;
}

// `arg`: the server's protocols in ALPN's wire format (a length byte before
// each name), after two bytes (big-endian) giving their total length.
static int tls_alpn(void *ssl, const unsigned char **out, unsigned char *outlen,
                    const unsigned char *in, unsigned int inlen, void *arg) {
  (void)ssl;
  const unsigned char *ours = arg;
  size_t n = ((size_t)ours[0] << 8) | ours[1];
  ours += 2;
  for (size_t i = 0; i < n && i + 1 + ours[i] <= n; i += 1 + (size_t)ours[i]) {
    for (size_t j = 0; j < inlen && j + 1 + in[j] <= inlen; j += 1 + (size_t)in[j]) {
      if (ours[i] == in[j] && memcmp(ours + i + 1, in + j + 1, ours[i]) == 0) {
        *out = in + j + 1;
        *outlen = in[j];
        return 0; // SSL_TLSEXT_ERR_OK
      }
    }
  }
  return 3; // SSL_TLSEXT_ERR_NOACK: go on without a protocol
}

// The address of callback `which`: 0 `pause`, 1 `alpn`.
uint64_t rain_tls_callback(int64_t which) {
  return which == 0 ? (uint64_t)(uintptr_t)tls_pause : (uint64_t)(uintptr_t)tls_alpn;
}

// ----- byte-level strings and number helpers (table intrinsics) -----

int64_t rain_os_str_byte_raw(const RainStr *s, int64_t i) {
  return i >= 0 && i < s->len ? (int64_t)(unsigned char)s->ptr[i] : -1;
}

void rain_os_str_byte_slice_raw(RainStr *out, const RainStr *s, int64_t start, int64_t count) {
  if (start < 0) start = 0;
  if (start > s->len) start = s->len;
  if (count < 0) count = 0;
  if (count > s->len - start) count = s->len - start;
  // A string is valid UTF-8, so a piece is too unless a cut splits a
  // character: unless it starts, or what follows it does, inside one.
  const unsigned char *p = (const unsigned char *)s->ptr + start;
  if (count == 0 ||
      ((p[0] & 0xC0) != 0x80 && (count == s->len - start || (p[count] & 0xC0) != 0x80))) {
    str_from(out, (const char *)p, (size_t)count);
    return;
  }
  Buf t = {0};
  utf8_lossy(&t, p, (size_t)count, 1);
  buf_into(&t, out);
}

// `String.from_bytes(bytes, start, count)`: the run as text, in one copy
// (invalid UTF-8 becomes U+FFFD); the range is clamped as byte_slice's is.
void rain_os_str_from_bytes_raw(RainStr *out, const RainArray *bytes, int64_t start, int64_t count) {
  if (start < 0) start = 0;
  if (start > bytes->len) start = bytes->len;
  if (count < 0) count = 0;
  if (count > bytes->len - start) count = bytes->len - start;
  Buf t = {0};
  utf8_lossy(&t, (const unsigned char *)bytes->ptr + start, (size_t)count, 1);
  buf_into(&t, out);
}

// Finds candidates with memchr on the first byte, then compares the rest.
int64_t rain_os_str_byte_index_raw(const RainStr *h, const RainStr *n, int64_t from) {
  if (from < 0) from = 0;
  if (from > h->len) from = h->len;
  if (n->len == 0) return from;
  if (n->len > h->len - from) return -1;
  const char *p = h->ptr + from, *end = h->ptr + (h->len - n->len) + 1;
  char first = n->ptr[0];
  size_t rest = (size_t)n->len - 1;
  while (p < end) {
    p = memchr(p, first, (size_t)(end - p));
    if (!p) return -1;
    if (rest == 0 || memcmp(p + 1, n->ptr + 1, rest) == 0) return (int64_t)(p - h->ptr);
    p++;
  }
  return -1;
}

// Whether `h`'s bytes from `at` start with `n`'s; ASCII case is ignored
// when `fold` is 1 (`String#bytes_at?`).
int64_t rain_os_str_bytes_at_raw(const RainStr *h, const RainStr *n, int64_t at, int64_t fold) {
  if (at < 0 || at > h->len || n->len > h->len - at) return 0;
  if (!fold) return memcmp(h->ptr + at, n->ptr, (size_t)n->len) == 0;
  for (int64_t i = 0; i < n->len; i++) {
    unsigned char a = (unsigned char)h->ptr[at + i], b = (unsigned char)n->ptr[i];
    if (a >= 'A' && a <= 'Z') a += 32;
    if (b >= 'A' && b <= 'Z') b += 32;
    if (a != b) return 0;
  }
  return 1;
}

int64_t rain_os_str_byte_rindex_raw(const RainStr *h, const RainStr *n, int64_t from) {
  if (n->len > h->len) return -1;
  if (from < 0) from = 0;
  if (from > h->len - n->len) from = h->len - n->len;
  for (int64_t i = from; i >= 0; i--) {
    if (n->len == 0 || memcmp(h->ptr + i, n->ptr, (size_t)n->len) == 0) return i;
  }
  return -1;
}

int64_t rain_os_str_char_at_byte_raw(const RainStr *s, int64_t i) {
  if (i < 0 || i >= s->len) return -1;
  const unsigned char *p = (const unsigned char *)s->ptr + i;
  unsigned char c = p[0];
  if (c < 0x80) return c;
  if ((c & 0xC0) == 0x80) return -1;
  int n = c >= 0xF0 ? 3 : c >= 0xE0 ? 2 : 1;
  // Bounded: a sequence that would run past the end isn't a character.
  if (n >= s->len - i) return -1;
  int64_t v = c & (0x3F >> n);
  for (int k = 1; k <= n; k++) v = (v << 6) | (p[k] & 0x3F);
  return v;
}

double rain_os_str_to_f64_raw(const RainStr *s) {
  // Plain decimals of at most 15 digits: the digits and the power of ten
  // are both exact as doubles, so dividing rounds as strtod does.
  static const double tens[] = {1e0, 1e1, 1e2,  1e3,  1e4,  1e5,  1e6,  1e7,
                                1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15};
  if (s->len > 0 && s->len <= 17) {
    int64_t i = s->ptr[0] == '-' || s->ptr[0] == '+';
    int64_t m = 0;
    int nd = 0, point = -1;
    for (; i < s->len; i++) {
      unsigned d = (unsigned)(unsigned char)s->ptr[i] - '0';
      if (d <= 9) {
        m = m * 10 + d;
        nd++;
      } else if (s->ptr[i] == '.' && point < 0) {
        point = nd;
      } else {
        break;
      }
    }
    if (i == s->len && nd > 0 && nd <= 15) {
      double v = (double)m / tens[point < 0 ? 0 : nd - point];
      return s->ptr[0] == '-' ? -v : v;
    }
  }
  char *c = os_cstr(s);
  if (!c) return NAN;
  char *end = 0;
  double v = strtod(c, &end);
  int ok = end && *end == 0 && end != c;
  free(c);
  return ok ? v : NAN;
}

int32_t rain_os_i32_chr_raw(int32_t n) {
  return (n >= 0 && n <= 0x10FFFF && !(n >= 0xD800 && n <= 0xDFFF)) ? n : 0xFFFD;
}

// `x` rounded to `d` decimal places: the Float64 nearest to the decimal
// number nearest to `x`'s exact value, halves to even. Scaling by a power
// of ten rounds (`2.675 * 100` is 267.5, though the 2.675 a Float64 holds is
// a little less), so what the product lost is worked out too, or the digits
// come from `%.*f`, which is exact.
double rain_os_f64_round_raw(double x, int64_t d) {
  static const double tens[] = {1e0,  1e1,  1e2,  1e3,  1e4,  1e5,  1e6,  1e7,
                                1e8,  1e9,  1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
                                1e16, 1e17, 1e18, 1e19, 1e20, 1e21, 1e22};
  if (d == 0) return nearbyint(x);
  if (!isfinite(x) || x == 0.0) return x;
  double a = fabs(x);
  if (d > 0) {
    // Past 325 places are only digits smaller than half the last bit of
    // any Float64.
    if (d > 325) return x;
    if (d <= 22) {
      // 10^d is exact, and `y + low` is exactly `a * 10^d`; below 2^52,
      // `low` is less than any step of `y`, so it only decides halves.
      double y = a * tens[d];
      if (y < 4503599627370496.0) {
        double n = floor(y), part = y - n;
        double low = fma(a, tens[d], -y);
        if (part > 0.5 ||
            (part == 0.5 && (low > 0 || (low == 0 && fmod(n, 2) == 1)))) {
          n += 1;
        }
        return copysign(n / tens[d], x);
      }
    }
    char b[640];
    snprintf(b, sizeof b, "%.*f", (int)d, x);
    return strtod(b, 0);
  }
  // To tens, hundreds and so on: `fmod` is exact, and so is 10^22.
  if (d < -309) return copysign(0.0, x);
  if (d >= -22) {
    double p = tens[-d];
    double low = fmod(a, p);
    int up = low * 2 > p || (low * 2 == p && fmod(a, p * 2) >= p);
    return copysign(up ? a + (p - low) : a - low, x);
  }
  // A number that reaches 10^23 is whole, and `%.0f` writes it exactly.
  if (a < 1e22) return copysign(0.0, x);
  char b[640];
  int cut = snprintf(b, sizeof b, "%.0f", a) + (int)d;
  if (cut < 0) return copysign(0.0, x);
  if (cut > 0) {
    snprintf(b, sizeof b, "%.*e", cut - 1, a);
    return copysign(strtod(b, 0), x);
  }
  // All its digits go: more than 5000... is one more digit, else 0.
  int more = b[0] > '5' || (b[0] == '5' && strspn(b + 1, "0") != strlen(b + 1));
  if (!more) return copysign(0.0, x);
  snprintf(b, sizeof b, "1e%d", (int)-d);
  return copysign(strtod(b, 0), x);
}

void rain_os_f64_format_raw(RainStr *out, double x, int64_t d) {
  if (d < 0) d = 0;
  if (d > 300) d = 300;
  int n = snprintf(0, 0, "%.*f", (int)d, x);
  char *b = malloc((size_t)n + 1);
  if (!b) out_of_memory();
  snprintf(b, (size_t)n + 1, "%.*f", (int)d, x);
  str_from(out, b, (size_t)n);
  free(b);
}

// The program's entry point, generated by the compiler; a test binary of
// a file with only tests has none.
__attribute__((weak)) void rain_main(void) {}

// Runs test i of a test binary (`rain test --release`); the compiler
// defines it there, and this empty one stands in elsewhere.
__attribute__((weak)) void rain_run_test(int64_t i) { (void)i; }

// A function C calls (`@[Export]`, `rain build --lib`) first sets up the
// runtime for its thread: allocation counting, a scheduler, and a call
// stack of its own for panic reports.
static _Thread_local int export_ready;

#if !RAIN_ONE_THREAD
static int export_claimed;
static int64_t export_threads;
#endif

void rain_export_enter(void) {
  if (export_ready) return;
  export_ready = 1;
  register_counter();
  const RainSite **stack = calloc(2 * RAIN_STACK_FRAMES, sizeof *stack);
  if (!stack) out_of_memory();
  rain_stack_base = stack;
#if RAIN_ONE_THREAD
  sched_init();
#else
  // The first thread to call an export runs `main_thread`'s scheduler and
  // `main_fiber`, as a program's main thread does. Every other one gets a
  // thread record and a fiber of its own, and its own arena stack: they
  // all shared the first one's (a `Shared` borrow's list, an arena, the
  // ready queue's fibers), which corrupted memory when two C threads called
  // exports at once (2026-11-02).
  if (!__atomic_exchange_n(&export_claimed, 1, __ATOMIC_ACQ_REL)) {
    sched_init();
    main_thread.all = &all_head;
    return;
  }
  Thread *t = calloc(1, sizeof *t);
  RainFiber *f = calloc(1, sizeof *f);
  if (!t || !f) out_of_memory();
  pthread_mutex_init(&t->lock, 0);
  t->wake_fd = -1;
  t->exported = 1;
  t->index = MAX_THREADS + (int)(__atomic_fetch_add(&export_threads, 1, __ATOMIC_RELAXED) % (SCOPE_ID_SPAN - MAX_THREADS));
  poller_init(t);
  f->id = __atomic_fetch_add(&next_id, 1, __ATOMIC_SEQ_CST);
  f->home = t;
  f->shadow = stack;
  f->barrier = -1;
  f->timer = -1;
  f->state = F_RUNNING;
  here = t;
  cur = f;
  all_head = all_tail = last_parked = f;
  t->all = &all_head;
  arena_stack = 0;
  arena_saved = 0;
  pthread_mutex_lock(&id_lock);
  id_put(f);
  pthread_mutex_unlock(&id_lock);
#endif
}

// The test a test server's child runs instead of main; -1 for main.
static int64_t test_index = -1;
// A batch child runs the test once per input, in this one process.
static int64_t **batch_inputs;
static int64_t *batch_counts;
static int64_t batch_size = -1;
// A worker child reads inputs from stdin itself, one at a time.
static int test_worker;

static int64_t *parse_choices(char *s, int64_t *count);
static int read_command(Buf *line);

// The marker after each batch or worker input that passed, on stdout and
// stderr, so the driver knows where each input's output ends.
static void batch_ok(void) {
  out_flush();
  write_all(1, "\x1erain-batch-ok\n", strlen("\x1erain-batch-ok\n"));
  write_all(2, "\x1erain-batch-ok\n", strlen("\x1erain-batch-ok\n"));
}

#if defined(__linux__) && defined(__GLIBC__) && !RAIN_WASM
#include <sys/prctl.h>

// The first allocation of the thread that runs the program makes it a
// malloc arena, and glibc (since 2.43 on some machines) asks for huge pages
// there: a program that allocates 100 bytes held 2 MiB. So the arena's
// first pages are small ones, made with huge pages off for the process,
// which has only this thread running yet; what the heap grows by after
// that gets huge pages as before.
static void small_first_arena(void) {
  if (prctl(PR_GET_THP_DISABLE, 0, 0, 0, 0) != 0) return;  // off already, or unknown
  if (prctl(PR_SET_THP_DISABLE, 1, 0, 0, 0) != 0) return;
  void *volatile p = malloc(1);
  free(p);
  prctl(PR_SET_THP_DISABLE, 0, 0, 0, 0);
}
#else
static void small_first_arena(void) {}
#endif

static void *run_main(void *arg) {
  small_first_arena();
  (void)arg;
  register_counter();
#if !RAIN_ONE_THREAD
#if !RAIN_ASAN && !defined(RAIN_LIBRARY)
  guard_init();
#endif
  guard_thread_init();
  // This thread runs `main_thread`'s scheduler, so an export entered on
  // another thread gets a thread of its own: `rain dev`'s eval entries
  // call `rain_export_enter` on its command thread, and taking over
  // `main_thread` there made it a new poller while the program waited on
  // the old one (a snapshot's wake-up then never reached it).
  __atomic_store_n(&export_claimed, 1, __ATOMIC_RELEASE);
#endif
  sched_init();
#if !RAIN_ONE_THREAD
  main_thread.all = &all_head;
  dev_busy();
#endif
  if (batch_size >= 0) {
    for (int64_t i = 0; i < batch_size; i++) {
      test_choices = batch_inputs[i];
      test_choice_count = batch_counts[i];
      rain_run_test(test_index);
      batch_ok();
    }
  } else if (test_worker) {
    // Until `end` or the end of input.
    Buf line = {0};
    while (read_command(&line)) {
      buf_add(&line, "", 1);
      if (strcmp(line.ptr, "end") == 0) break;
      free(test_choices);
      test_choices = parse_choices(line.ptr, &test_choice_count);
      rain_run_test(test_index);
      batch_ok();
    }
    buf_free(&line);
  } else if (test_index >= 0)
    rain_run_test(test_index);
  else
    rain_main();
#if !RAIN_ONE_THREAD
  // For tests that must show fibers ran on several threads (there's no
  // API for a fiber's thread: SPEC §9 promises nothing about it).
  if (env_flag("RAIN_REPORT_THREADS")) {
    out_flush();
    int used = 0, n = __atomic_load_n(&nthreads, __ATOMIC_SEQ_CST);
    for (int i = 0; i < n; i++) used += __atomic_load_n(&threads[i]->ran, __ATOMIC_RELAXED) != 0;
    fprintf(stderr, "rain: fibers ran on %d of %d threads\n", used, n);
  }
#endif
  sched_end();
  retire_counter();
#if !RAIN_ONE_THREAD
  if (dev_copy) {
    out_flush();
    exit(0);
  }
#endif
  return 0;
}

// Reads one line from fd 0 into `line` (without the newline); 0 at end of
// input.
static int read_command(Buf *line) {
  line->len = 0;
  for (;;) {
    char c;
    ssize_t n = read(0, &c, 1);
    if (n < 0 && errno == EINTR) continue;
    if (n <= 0) return line->len > 0;
    if (c == '\n') return 1;
    buf_add(line, &c, 1);
  }
}

// Parses `COUNT CHOICE...` from `s`: the choices, and their number in
// `*count`.
static int64_t *parse_choices(char *s, int64_t *count) {
  char *end;
  int64_t n = strtoll(s, &end, 10);
  s = end;
  if (n < 0) n = 0;
  int64_t *choices = calloc((size_t)n + 1, sizeof(int64_t));
  if (!choices) out_of_memory();
  for (int64_t i = 0; i < n; i++) {
    choices[i] = strtoll(s, &end, 10);
    s = end;
  }
  *count = n;
  return choices;
}

#if !RAIN_ONE_THREAD
// Reads one case's command from stdin into `cmd`, as the text the child
// parses: its line, and for `batch INDEX K` its K input lines, each ending
// in a newline. 0 at the end of input.
static int read_case(Buf *cmd, Buf *line) {
  cmd->len = 0;
  if (!read_command(line)) return 0;
  buf_add(cmd, line->ptr, line->len);
  buf_add(cmd, "\n", 1);
  if (line->len > 6 && strncmp(line->ptr, "batch ", 6) == 0) {
    buf_add(line, "", 1);
    char *end;
    (void)strtoll(line->ptr + 6, &end, 10);
    int64_t k = strtoll(end, &end, 10);
    for (int64_t i = 0; i < k; i++) {
      if (!read_command(line)) exit(0);
      buf_add(cmd, line->ptr, line->len);
      buf_add(cmd, "\n", 1);
    }
  }
  return 1;
}

// In a test server's child: reads its case's command from `fd` (see
// `read_case`) and sets up to run it. The server closing `fd` with nothing
// written means there's no case: the child exits.
static void child_case(int fd) {
  Buf text = {0};
  char b[4096];
  for (;;) {
    ssize_t n = read(fd, b, sizeof b);
    if (n < 0 && errno == EINTR) continue;
    if (n <= 0) break;
    buf_add(&text, b, (size_t)n);
  }
  close(fd);
  if (text.len == 0) _exit(0);
  buf_add(&text, "", 1);
  char *s = text.ptr, *end;
  char *next = strchr(s, '\n');
  if (next) *next++ = 0;
  // `batch INDEX K` and K lines of `COUNT CHOICE...`: this child runs test
  // INDEX on each input in turn, instead of one child per input.
  // `worker INDEX`: this child reads `COUNT CHOICE...` lines from stdin
  // itself and runs each as it comes, until `end` (for shrinking, which
  // decides each input from the last one's result).
  int batch = strncmp(s, "batch ", 6) == 0;
  int worker = strncmp(s, "worker ", 7) == 0;
  if (batch) s += 6;
  if (worker) s += 7;
  int64_t index = strtoll(s, &end, 10);
  s = end;
  if (batch) {
    int64_t k = strtoll(s, &end, 10);
    if (k < 0) k = 0;
    batch_inputs = calloc((size_t)k + 1, sizeof *batch_inputs);
    batch_counts = calloc((size_t)k + 1, sizeof *batch_counts);
    if (!batch_inputs || !batch_counts) out_of_memory();
    for (int64_t i = 0; i < k; i++) {
      char *line = next ? next : (char *)"";
      next = strchr(line, '\n');
      if (next) *next++ = 0;
      batch_inputs[i] = parse_choices(line, &batch_counts[i]);
    }
    batch_size = k;
  } else if (!worker) {
    test_choices = parse_choices(s, &test_choice_count);
  }
  buf_free(&text);
  if (!worker) {
    int null = open("/dev/null", O_RDONLY);
    if (null >= 0) {
      dup2(null, 0);
      close(null);
    }
  }
  test_worker = worker;
  test_index = index;
  in_test = 1;
  // Only a test's own code sees it: in a program built without tests
  // (`rain_run_test` is the weak one, which runs nothing), and for main
  // (-1), the world stays real.
#if RAIN_TEST_WORLD
  if (index >= 0) test_world_start(index);
#endif
}

// Forks a child that waits for its case (`child_case`); in the server,
// `*fd` is where to write it. Returns the child's pid (0 in the child,
// which has read its case), or -1.
static pid_t fork_child(int *fd) {
  int p[2];
  if (pipe(p) != 0) return -1;
  pid_t pid = fork();
  if (pid == 0) {
    close(p[1]);
    child_case(p[0]);
    return 0;
  }
  close(p[0]);
  if (pid < 0) {
    close(p[1]);
    return -1;
  }
  *fd = p[1];
  return pid;
}

// `RAIN_TEST_SERVER=1`: the test binary `rain test` drives. Each command
// on stdin (`read_case`; see `child_case` for batches and workers) runs in
// a forked child, exactly as the program would run it from the start, and
// the child exits. Then this process writes `\x1erain-case-end STATUS` and
// a newline to stdout and `\x1erain-case-end` and a newline to stderr, so
// the driver knows where the case's output ends. STATUS is the exit code,
// or 128 plus the signal. Returns in the child; exits at the end of input.
//
// Cases run one at a time, each child gone before the next starts. The
// child for the next case is forked while a case runs and waits for its
// command (a fork takes about half of what a small case costs on macOS):
// it's a copy of this process, which a case can't change, so it starts
// from the same clean state a child forked for the command would.
static void test_server(void) {
  Buf line = {0}, cmd = {0};
  int spare_fd = -1;
  pid_t spare = fork_child(&spare_fd);
  if (spare == 0) goto child;
  while (read_case(&cmd, &line)) {
    pid_t pid = spare;
    if (pid < 0) {
      pid = fork_child(&spare_fd);
      if (pid == 0) goto child;
    }
    if (pid > 0) {
      write_all(spare_fd, cmd.ptr, cmd.len);
      close(spare_fd);
    }
    spare = fork_child(&spare_fd);
    if (spare == 0) goto child;
    int status = 0;
    int code = 1;
    if (pid > 0) {
      while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {
      }
      code = WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
    }
    char t[64];
    int tn = snprintf(t, sizeof t, "\x1erain-case-end %d\n", code);
    write_all(1, t, (size_t)tn);
    write_all(2, "\x1erain-case-end\n", strlen("\x1erain-case-end\n"));
  }
  // The spare sees its pipe close with no case, and exits.
  exit(0);
child:
  buf_free(&line);
  buf_free(&cmd);
}
#endif

#if !RAIN_ONE_THREAD && !defined(RAIN_LIBRARY)
// ----- rain dev -----

// `rain dev` runs a dev build (`rain build --fast`) with `RAIN_DEV_SOCKET`
// naming a Unix socket it listens on, and sends each edit as a patch: a
// shared object whose constructor points the edited functions' slots at
// their new bodies (docs/dev.md). This thread loads them: for each line
// `load PATH` it answers `ok`, or `error ` and the reason. Once an edit's
// patches are in, `swaps N` sets what `Os.dev_swaps` returns, and
// `diagnostics LEN` with the bytes after it what `Os.dev_diagnostics` does
// (each answers `ok`).
//
// On macOS (arm64) the first `dlopen` of a new file costs about 90 ms, so
// `rain dev` links patches itself (crates/driver/src/macho.rs) and writes
// them into memory reserved here, with these commands:
//   region              -> ok BASE TEXT DATA: where the program's Mach-O
//                          header is, a MAP_JIT region for code and
//                          constants, and a writable one for data
//   sym\nNAME\n...\n\n  -> ok ADDR...: dlsym of each (0 if missing)
//   write ADDR LEN\nBYTES -> ok: copies LEN bytes to ADDR
//   exec ADDR LEN       -> ok: makes written code visible to execution
//   call ADDR           -> ok: calls a patch's constructor
static int dev_read_full(int fd, char *p, size_t n) {
  while (n > 0) {
    ssize_t r = read(fd, p, n);
    if (r <= 0) return 0;
    p += r;
    n -= (size_t)r;
  }
  return 1;
}

static int dev_read_line(int fd, Buf *line) {
  line->len = 0;
  for (;;) {
    char c;
    if (read(fd, &c, 1) <= 0) return 0;
    if (c == '\n') break;
    buf_add(line, &c, 1);
  }
  buf_add(line, "", 1);
  return 1;
}

// Writes to `rain dev` don't interleave: the command thread's answers and
// a panicking thread's report (dev_send_panic).
static pthread_mutex_t dev_write_lock = PTHREAD_MUTEX_INITIALIZER;

static void dev_reply(int fd, const char *s) {
  pthread_mutex_lock(&dev_write_lock);
  write_all(fd, s, strlen(s));
  pthread_mutex_unlock(&dev_write_lock);
}

#if defined(__APPLE__) && defined(__aarch64__)
#include <libkern/OSCacheControl.h>
extern const char _mh_execute_header;
#define DEV_TEXT_SIZE ((size_t)256 << 20)
#define DEV_DATA_SIZE ((size_t)64 << 20)
#if RAIN_UNWIND
// libunwind's: registers one DWARF FDE for code it can't otherwise find.
void __register_frame(const void *fde);
#endif
static char *dev_text, *dev_data;


// Answers the loader's commands; 0 if `cmd` isn't one of them.
static int dev_loader(int fd, const char *cmd) {
  char t[96];
  if (strcmp(cmd, "region") == 0) {
    if (!dev_text) {
      void *p = mmap(0, DEV_TEXT_SIZE, PROT_READ | PROT_WRITE | PROT_EXEC,
                     MAP_PRIVATE | MAP_ANON | MAP_JIT, -1, 0);
      // Data right after the code, so code can reach it (within 4 GB).
      void *d = p == MAP_FAILED ? MAP_FAILED
                                : mmap((char *)p + DEV_TEXT_SIZE, DEV_DATA_SIZE,
                                       PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
      if (p == MAP_FAILED || d == MAP_FAILED) {
        dev_reply(fd, "error can't reserve memory for patches\n");
        return 1;
      }
      dev_text = p;
      dev_data = d;
    }
    snprintf(t, sizeof t, "ok %llu %llu %llu\n", (unsigned long long)(uintptr_t)&_mh_execute_header,
             (unsigned long long)(uintptr_t)dev_text, (unsigned long long)(uintptr_t)dev_data);
    dev_reply(fd, t);
    return 1;
  }
  unsigned long long addr, len;
  if (sscanf(cmd, "write %llu %llu", &addr, &len) == 2) {
    char *p = (char *)(uintptr_t)addr;
    int code = dev_text && p >= dev_text && p + len <= dev_text + DEV_TEXT_SIZE;
    int data = dev_data && p >= dev_data && p + len <= dev_data + DEV_DATA_SIZE;
    if (!code && !data) {
      dev_reply(fd, "error write outside the patch regions\n");
      return 1;
    }
    char *tmp = malloc(len ? len : 1);
    if (!tmp || !dev_read_full(fd, tmp, len)) _exit(0);
    // A MAP_JIT page is writable or executable per thread: only this one
    // writes, while others run code elsewhere.
    if (code) pthread_jit_write_protect_np(0);
    memcpy(p, tmp, len);
    if (code) pthread_jit_write_protect_np(1);
    free(tmp);
    dev_reply(fd, "ok\n");
    return 1;
  }
  if (sscanf(cmd, "exec %llu %llu", &addr, &len) == 2) {
    sys_icache_invalidate((void *)(uintptr_t)addr, (size_t)len);
    dev_reply(fd, "ok\n");
    return 1;
  }
  if (sscanf(cmd, "call %llu", &addr) == 1) {
    ((void (*)(void))(uintptr_t)addr)();
    dev_reply(fd, "ok\n");
    return 1;
  }
  // A patch's FDE (made by `rain dev` from its compact unwind entries), so
  // a panic unwinds through the patch's code (SPEC §7).
  if (sscanf(cmd, "frame %llu", &addr) == 1) {
#if RAIN_UNWIND
    __register_frame((const void *)(uintptr_t)addr);
#endif
    dev_reply(fd, "ok\n");
    return 1;
  }
  return 0;
}
#else
static int dev_loader(int fd, const char *cmd) {
  (void)fd;
  (void)cmd;
  return 0;
}
#endif

// Looking at a stopped program (`rain dev --api`, docs/dev.md):
//   pause          -> ok stopped | ok running: stops the program at its
//                     next safe points (`running`: a thread is still in a
//                     system call after a second)
//   fibers         -> ok ID:STATE:DEPTH:STACK ...: each unfinished fiber,
//                     its frames' count and call stack (sites, then frame
//                     tables RAIN_STACK_FRAMES entries on)
//   read ADDR LEN  -> ok HEX: memory, through a pipe so a bad address is
//                     an error, not a crash
//   resume         -> ok
//   sym\nNAME\n...\n\n -> ok ADDR...: dlsym of each (0 if missing)
//   eval ADDR ARG   -> ok | panic HEX: runs a snippet's entry (`rain dev`
//                     compiled it into a patch) with ARG, on this thread;
//                     before that, `seen ADDR` while `rain dev` reads the
//                     value the snippet shows (commands until `done`)
static int dev_read_pipe[2] = {-1, -1};
static _Thread_local int dev_agent_fd = -1;

static int dev_inspect(int fd, const char *cmd);

// What an eval snippet shows (`rain_dev_see` in dev builds calls this):
// `rain dev` reads it while this waits.
void rain_dev_seen(const void *value) {
  int fd = dev_agent_fd;
  if (fd < 0) return;
  char t[48];
  snprintf(t, sizeof t, "seen %llu\n", (unsigned long long)(uintptr_t)value);
  dev_reply(fd, t);
  Buf line = {0};
  while (dev_read_line(fd, &line)) {
    if (strcmp(line.ptr, "done") == 0) break;
    if (!dev_inspect(fd, line.ptr)) dev_reply(fd, "error unknown command\n");
  }
  buf_free(&line);
}

// glibc 2.35 (Ubuntu 22.04) declares it only under `_GNU_SOURCE`; its
// value there, in later versions and in musl.
#if defined(__linux__) && !defined(RTLD_DEFAULT)
#define RTLD_DEFAULT ((void *)0)
#endif

static int dev_inspect(int fd, const char *cmd) {
  if (strcmp(cmd, "sym") == 0) {
    char t[48];
    Buf name = {0}, out = {0};
    buf_add(&out, "ok", 2);
    while (dev_read_line(fd, &name) && name.len > 1) {
      void *a = dlsym(RTLD_DEFAULT, name.ptr);
      int k = snprintf(t, sizeof t, " %llu", (unsigned long long)(uintptr_t)a);
      buf_add(&out, t, (size_t)k);
    }
    buf_add(&out, "\n", 1);
    write_all(fd, out.ptr, out.len);
    buf_free(&name);
    buf_free(&out);
    return 1;
  }
  {
    unsigned long long fn, arg;
    if (sscanf(cmd, "eval %llu %llu", &fn, &arg) == 2) {
      sigjmp_buf escape;
      dev_agent_fd = fd;
      if (sigsetjmp(escape, 0) == 0) {
        dev_eval_escape = &escape;
        ((void (*)(void *))(uintptr_t)fn)((void *)(uintptr_t)arg);
        dev_eval_escape = 0;
        out_flush();
        dev_reply(fd, "ok\n");
      } else {
        dev_eval_escape = 0;
        out_flush();
        static const char hex[] = "0123456789abcdef";
        Buf out = {0};
        buf_add(&out, "panic ", 6);
        for (size_t k = 0; k < dev_eval_report.len; k++) {
          unsigned char c = (unsigned char)dev_eval_report.ptr[k];
          char h[2] = {hex[c >> 4], hex[c & 15]};
          buf_add(&out, h, 2);
        }
        buf_add(&out, "\n", 1);
        write_all(fd, out.ptr, out.len);
        buf_free(&out);
        buf_free(&dev_eval_report);
      }
      return 1;
    }
  }
  if (strcmp(cmd, "pause") == 0) {
    pthread_mutex_lock(&dev_lock);
    rain_dev_pause = 1;
    struct timespec until;
    clock_gettime(CLOCK_REALTIME, &until);
    until.tv_sec += 1;
    int stopped = 1;
    while (dev_active > 0) {
      if (pthread_cond_timedwait(&dev_cond, &dev_lock, &until) != 0) {
        stopped = dev_active == 0;
        break;
      }
    }
    pthread_mutex_unlock(&dev_lock);
    dev_reply(fd, stopped ? "ok stopped\n" : "ok running\n");
    return 1;
  }
  if (strcmp(cmd, "resume") == 0) {
    pthread_mutex_lock(&dev_lock);
    rain_dev_pause = 0;
    pthread_cond_broadcast(&dev_cond);
    pthread_mutex_unlock(&dev_lock);
    dev_reply(fd, "ok\n");
    return 1;
  }
  if (strcmp(cmd, "fibers") == 0) {
    Buf out = {0};
    buf_add(&out, "ok", 2);
    char t[160];
    int n = __atomic_load_n(&nthreads, __ATOMIC_SEQ_CST);
    for (int i = 0; i < n; i++) {
      Thread *th = threads[i];
      if (!th || !th->all) continue;
      for (RainFiber *f = *th->all; f; f = f->next) {
        if (f->id < 0 || f->state == F_DONE) continue;
        const char *state = f->state == F_RUNNING ? (f->dev_stopped ? "stopped" : "running")
                            : f->state == F_READY ? "ready"
                                                  : "waiting";
        int64_t depth = f->state == F_RUNNING && !f->dev_stopped ? 0 : f->depth;
        int k = snprintf(t, sizeof t, " %lld:%s:%lld:%llu", (long long)f->id, state,
                         (long long)depth, (unsigned long long)(uintptr_t)f->shadow);
        buf_add(&out, t, (size_t)k);
      }
    }
    buf_add(&out, "\n", 1);
    write_all(fd, out.ptr, out.len);
    buf_free(&out);
    return 1;
  }
  unsigned long long addr, len;
  if (sscanf(cmd, "read %llu %llu", &addr, &len) == 2) {
    if (len > (1 << 20)) {
      dev_reply(fd, "error read too long\n");
      return 1;
    }
    if (dev_read_pipe[0] < 0 && pipe(dev_read_pipe) != 0) {
      dev_reply(fd, "error no pipe\n");
      return 1;
    }
    static const char hex[] = "0123456789abcdef";
    Buf out = {0};
    buf_add(&out, "ok ", 3);
    char chunk[4096];
    for (unsigned long long done = 0; done < len;) {
      size_t n = len - done < sizeof chunk ? (size_t)(len - done) : sizeof chunk;
      // write() fails with EFAULT instead of faulting on a bad address.
      if (write(dev_read_pipe[1], (const char *)(uintptr_t)(addr + done), n) != (ssize_t)n ||
          !dev_read_full(dev_read_pipe[0], chunk, n)) {
        buf_free(&out);
        dev_reply(fd, "error bad address\n");
        return 1;
      }
      for (size_t k = 0; k < n; k++) {
        char h[2] = {hex[(unsigned char)chunk[k] >> 4], hex[chunk[k] & 15]};
        buf_add(&out, h, 2);
      }
      done += n;
    }
    buf_add(&out, "\n", 1);
    write_all(fd, out.ptr, out.len);
    buf_free(&out);
    return 1;
  }
  return 0;
}

// ----- rain dev: snapshots -----
//
// A snapshot is a copy of the stopped program, made with fork() by the
// program's own thread at its safe point (so only a program with one
// thread has them). The copy closes its files, keeping their numbers,
// and waits on a connection of its own. Rolling back forks the copy
// again: the new process becomes the program, taking over the files the
// old program still has open (one closed since the snapshot stays closed,
// as in the interpreter, even if its number was used again), and the copy
// waits on for another rollback.
//   snapshot       -> ok PID: the copy, which connects with `snapshot PID`
//   handoff PATH   -> ok: sends this program's files to the copy at PATH,
//                     then this program ends
// A waiting copy answers, on its connection:
//   activate [PATH] -> ok PID: the process that becomes the program, which
//                     takes the files handed over at PATH and connects
//                     with `live PID`
//   kill PID       -> ok: ends one it started
// and says `ended PID CODE` when one ends (CODE: its exit code, or minus
// the signal that ended it).
static int dev_socket = -1;  // this process's connection to rain dev

// Sends a panic's raw report to `rain dev` (`panic LEN`, then the bytes);
// 0 when there's no connection, and the caller prints it itself.
static int dev_send_panic(const char *raw, size_t n) {
  if (dev_socket < 0) return 0;
  char head[48];
  int k = snprintf(head, sizeof head, "panic %zu\n", n);
  pthread_mutex_lock(&dev_write_lock);
  write_all(dev_socket, head, (size_t)k);
  write_all(dev_socket, raw, n);
  pthread_mutex_unlock(&dev_write_lock);
  return 1;
}
static int dev_fork_pipe[2] = {-1, -1};
static int dev_chld_pipe[2] = {-1, -1};
// The program's files when the snapshot was taken: numbers and what each
// was (`dev_fd_id`).
static int dev_snap_fds[DEV_MAX_FDS], dev_snap_count;
static uint64_t dev_snap_id[DEV_MAX_FDS][2];
static int dev_fds[DEV_MAX_FDS], dev_got_num[DEV_MAX_FDS], dev_got_fd[DEV_MAX_FDS],
    dev_got_exec[DEV_MAX_FDS];

static void dev_start_agent(int fd);

#if defined(__APPLE__)
#include <libproc.h>
#include <sys/proc_info.h>
#endif

// Which file `fd` is, so a number that now means another one (closed and
// reused since the snapshot) isn't taken for it: its device and inode, or
// on macOS, whose internet sockets all have inode 0, the kernel's handle
// for a socket and its generation count.
static void dev_fd_id(int fd, uint64_t id[2]) {
  struct stat st;
  id[0] = id[1] = 0;
  if (fstat(fd, &st) != 0) return;
  id[0] = (uint64_t)st.st_dev;
  id[1] = (uint64_t)st.st_ino;
#if defined(__APPLE__)
  struct socket_fdinfo si;
  if (S_ISSOCK(st.st_mode) &&
      proc_pidfdinfo(getpid(), fd, PROC_PIDFDSOCKETINFO, &si, sizeof si) == (int)sizeof si) {
    // The kernel reuses a closed socket's handle; an internet socket's
    // generation count tells them apart.
    id[0] = si.psi.soi_so;
    if (si.psi.soi_kind == SOCKINFO_TCP) id[1] = si.psi.soi_proto.pri_tcp.tcpsi_ini.insi_gencnt;
    else if (si.psi.soi_kind == SOCKINFO_IN) id[1] = si.psi.soi_proto.pri_in.insi_gencnt;
  }
#endif
}

// The runtime's own files, which aren't the program's.
static int dev_internal(int fd) {
  return fd == dev_socket || fd == dev_read_pipe[0] || fd == dev_read_pipe[1] ||
         fd == dev_fork_pipe[0] || fd == dev_fork_pipe[1] || fd == main_thread.poller ||
         fd == main_thread.wake_fd;
}

// This process's open files above 2 (`all`: the runtime's own too).
static int dev_list_fds(int *out, int all) {
  DIR *d = opendir("/dev/fd");
  if (!d) return 0;
  int self = dirfd(d), n = 0;
  struct dirent *e;
  while ((e = readdir(d)) && n < DEV_MAX_FDS) {
    if (e->d_name[0] < '0' || e->d_name[0] > '9') continue;
    int fd = atoi(e->d_name);
    if (fd <= 2 || fd == self || (!all && dev_internal(fd))) continue;
    out[n++] = fd;
  }
  closedir(d);
  return n;
}

static int dev_connect(void) {
  const char *path = getenv("RAIN_DEV_SOCKET");
  struct sockaddr_un a = {.sun_family = AF_UNIX};
  if (!path || strlen(path) >= sizeof a.sun_path) return -1;
  memcpy(a.sun_path, path, strlen(path) + 1);
  int fd = socket(AF_UNIX, SOCK_STREAM, 0);
  if (fd < 0) return -1;
  if (connect(fd, (struct sockaddr *)&a, sizeof a) != 0) {
    close(fd);
    return -1;
  }
  // Not for programs this one starts.
  fcntl(fd, F_SETFD, FD_CLOEXEC);
  return fd;
}

static int dev_listen(const char *path) {
  struct sockaddr_un a = {.sun_family = AF_UNIX};
  if (strlen(path) >= sizeof a.sun_path) return -1;
  memcpy(a.sun_path, path, strlen(path) + 1);
  int fd = socket(AF_UNIX, SOCK_STREAM, 0);
  if (fd < 0) return -1;
  unlink(path);
  if (bind(fd, (struct sockaddr *)&a, sizeof a) != 0 || listen(fd, 1) != 0) {
    close(fd);
    return -1;
  }
  return fd;
}

static void dev_hello(int fd, const char *what) {
  char t[64];
  int k = snprintf(t, sizeof t, "%s %lld\n", what, (long long)getpid());
  write_all(fd, t, (size_t)k);
}

static void dev_on_chld(int sig) {
  (void)sig;
  int e = errno;
  (void)!write(dev_chld_pipe[1], "c", 1);
  errno = e;
}

// Says which processes this copy started have ended (`only`: waits for
// that one).
static void dev_reap(int conn, pid_t only) {
  int st;
  pid_t p;
  while ((p = waitpid(only ? only : -1, &st, only ? 0 : WNOHANG)) > 0) {
    int code = WIFEXITED(st) ? WEXITSTATUS(st) : WIFSIGNALED(st) ? -WTERMSIG(st) : 0;
    char t[64];
    int k = snprintf(t, sizeof t, "ended %lld %d\n", (long long)p, code);
    write_all(conn, t, (size_t)k);
    if (only) break;
  }
}

// The snapshot waits for rollbacks; returns in the process that becomes
// the program, with the socket its files come on (-1: none).
static int dev_dormant(void) {
  sig_dormant();
  int n = dev_list_fds(dev_fds, 1);
  for (int i = 0; i < n; i++) close(dev_fds[i]);
  dev_socket = dev_read_pipe[0] = dev_read_pipe[1] = -1;
  dev_fork_pipe[0] = dev_fork_pipe[1] = -1;
  main_thread.poller = main_thread.wake_fd = -1;
  int conn = dev_connect();
  if (conn < 0 || pipe(dev_chld_pipe) != 0) _exit(0);
  dev_hello(conn, "snapshot");
  struct sigaction sa;
  memset(&sa, 0, sizeof sa);
  sa.sa_handler = dev_on_chld;
  sa.sa_flags = SA_RESTART | SA_NOCLDSTOP;
  sigaction(SIGCHLD, &sa, 0);
  Buf line = {0};
  for (;;) {
    struct pollfd p[2] = {{conn, POLLIN, 0}, {dev_chld_pipe[0], POLLIN, 0}};
    if (poll(p, 2, -1) < 0) {
      if (errno == EINTR) continue;
      _exit(0);
    }
    if (p[1].revents) {
      char c[16];
      (void)!read(dev_chld_pipe[0], c, sizeof c);
      dev_reap(conn, 0);
    }
    if (!p[0].revents) continue;
    if (!dev_read_line(conn, &line)) {
      // `rain dev` let it go: so does what it started.
      _exit(0);
    }
    long long v;
    if (strncmp(line.ptr, "activate", 8) == 0) {
      int l = -1;
      if (line.ptr[8] == ' ' && (l = dev_listen(line.ptr + 9)) < 0) {
        dev_reply(conn, "error can't listen for the files\n");
        continue;
      }
      pid_t pid = fork();
      if (pid == 0) {
        close(conn);
        close(dev_chld_pipe[0]);
        close(dev_chld_pipe[1]);
        dev_chld_pipe[0] = dev_chld_pipe[1] = -1;
        signal(SIGCHLD, SIG_DFL);
        buf_free(&line);
        return l;
      }
      if (l >= 0) close(l);
      char t[64];
      snprintf(t, sizeof t, "ok %lld\n", (long long)pid);
      dev_reply(conn, pid < 0 ? "error can't fork\n" : t);
    } else if (sscanf(line.ptr, "kill %lld", &v) == 1) {
      kill((pid_t)v, SIGKILL);
      dev_reap(conn, (pid_t)v);
      dev_reply(conn, "ok\n");
    } else {
      dev_reply(conn, "error unknown command\n");
    }
  }
}

// In the process that becomes the program: takes the old program's files
// (those the snapshot had, at their numbers), a poller of its own and a
// connection to rain dev. It stays stopped until `resume`.
static void dev_become_live(int l) {
  int top = 3, ng = 0;
  for (int i = 0; i < dev_snap_count; i++)
    if (dev_snap_fds[i] >= top) top = dev_snap_fds[i] + 1;
  if (l >= 0) {
    // Out of the way of the numbers the files go back to.
    int hl = fcntl(l, F_DUPFD_CLOEXEC, top);
    close(l);
    int c = hl < 0 ? -1 : accept(hl, 0, 0);
    if (hl >= 0) close(hl);
    if (c >= 0) {
      int hc = fcntl(c, F_DUPFD_CLOEXEC, top);
      close(c);
      c = hc;
    }
    for (; c >= 0;) {
      int32_t msg[2];
      char cbuf[CMSG_SPACE(sizeof(int))];
      struct iovec io = {msg, sizeof msg};
      struct msghdr m;
      memset(&m, 0, sizeof m);
      m.msg_iov = &io;
      m.msg_iovlen = 1;
      m.msg_control = cbuf;
      m.msg_controllen = sizeof cbuf;
      ssize_t r = recvmsg(c, &m, 0);
      if (r != (ssize_t)sizeof msg || msg[0] < 0) break;
      struct cmsghdr *h = CMSG_FIRSTHDR(&m);
      if (!h || h->cmsg_level != SOL_SOCKET || h->cmsg_type != SCM_RIGHTS) continue;
      int fd;
      memcpy(&fd, CMSG_DATA(h), sizeof fd);
      int high = fcntl(fd, F_DUPFD, top);
      close(fd);
      if (high < 0) continue;
      if (ng == DEV_MAX_FDS) {
        close(high);
        continue;
      }
      dev_got_num[ng] = msg[0];
      dev_got_exec[ng] = msg[1];
      dev_got_fd[ng++] = high;
    }
    if (c >= 0) {
      (void)!write(c, "k", 1);
      close(c);
    }
  }
  for (int i = 0; i < ng; i++) {
    uint64_t id[2];
    dev_fd_id(dev_got_fd[i], id);
    int kept = 0;
    for (int j = 0; j < dev_snap_count && !kept; j++)
      kept = dev_snap_fds[j] == dev_got_num[i] && dev_snap_id[j][0] == id[0] &&
             dev_snap_id[j][1] == id[1];
    if (kept && dup2(dev_got_fd[i], dev_got_num[i]) >= 0 && dev_got_exec[i])
      fcntl(dev_got_num[i], F_SETFD, FD_CLOEXEC);
    close(dev_got_fd[i]);
  }
  // Signal watchers' files aren't passed on (a kqueue can't be): made anew.
  sig_revive();
  // The snapshot's other files were closed since.
  int z = open("/dev/null", O_RDWR | O_CLOEXEC);
  int null = z < 0 ? -1 : fcntl(z, F_DUPFD_CLOEXEC, top);
  if (z >= 0) close(z);
  for (int j = 0; j < dev_snap_count; j++) {
    int n = dev_snap_fds[j];
    if (fcntl(n, F_GETFD) >= 0 || n >= DEV_MAX_FDS) continue;
    dev_dead[n] = 1;
    if (null >= 0 && dup2(null, n) >= 0) fcntl(n, F_SETFD, FD_CLOEXEC);
  }
  if (null >= 0) close(null);
  dev_copy = 1;
  poller_init(&main_thread);
#if RAIN_KQUEUE
  // Changes queued for the old poller don't apply to the new one.
  io_nchanges = 0;
#endif
  // Fibers waiting on sockets wait on this poller now; one whose socket
  // is gone wakes to find it closed.
  for (RainFiber *f = all_head; f; f = f->next) {
    if (f->state != F_PARKED || f->park != P_IO) continue;
    if (dev_dead_fd(f->io_fd)) wake(f, W_IO);
    else io_arm(f);
  }
  // Lookups the snapshot was waiting for are asked again.
  dns_resume();
  int fd = dev_connect();
  if (fd < 0) _exit(1);
  dev_hello(fd, "live");
  dev_start_agent(fd);
}

// Run by the program's stopped thread when a snapshot is asked for.
static void dev_make_snapshot(void) {
  out_flush();
  int n = dev_list_fds(dev_fds, 0);
  for (int i = 0; i < n; i++) dev_fd_id(dev_fds[i], dev_snap_id[i]);
  pid_t pid = fork();
  if (pid != 0) {
    int64_t v = pid;
    write_all(dev_fork_pipe[1], (const char *)&v, sizeof v);
    return;
  }
  memcpy(dev_snap_fds, dev_fds, (size_t)n * sizeof *dev_fds);
  dev_snap_count = n;
  dev_become_live(dev_dormant());
}

// Answers `snapshot` and `handoff`; 0 for other commands.
static int dev_snapshots(int fd, const char *cmd) {
  if (strcmp(cmd, "snapshot") == 0) {
    pthread_mutex_lock(&dev_lock);
    const char *why = !rain_dev_pause || dev_active > 0 ? "error the program isn't stopped\n"
                      : __atomic_load_n(&nthreads, __ATOMIC_SEQ_CST) > 1
                          ? "error threads the program runs on more than one thread\n"
                          : pipe(dev_fork_pipe) != 0 ? "error no pipe\n"
                                                     : 0;
    if (why) {
      pthread_mutex_unlock(&dev_lock);
      dev_reply(fd, why);
      return 1;
    }
    fcntl(dev_fork_pipe[0], F_SETFD, FD_CLOEXEC);
    fcntl(dev_fork_pipe[1], F_SETFD, FD_CLOEXEC);
    dev_fork = dev_make_snapshot;
    dev_fork_wanted = 1;
    pthread_cond_broadcast(&dev_cond);
    pthread_mutex_unlock(&dev_lock);
    // A thread waiting in its poller comes to `dev_busy`.
    kick(&main_thread);
    int64_t pid = -1;
    struct pollfd p = {dev_fork_pipe[0], POLLIN, 0};
    int ok = poll(&p, 1, 5000) == 1 && dev_read_full(dev_fork_pipe[0], (char *)&pid, sizeof pid);
    pthread_mutex_lock(&dev_lock);
    dev_fork_wanted = 0;
    pthread_mutex_unlock(&dev_lock);
    close(dev_fork_pipe[0]);
    close(dev_fork_pipe[1]);
    dev_fork_pipe[0] = dev_fork_pipe[1] = -1;
    char t[64];
    snprintf(t, sizeof t, "ok %lld\n", (long long)pid);
    dev_reply(fd, ok && pid > 0 ? t : "error the program didn't make the snapshot\n");
    return 1;
  }
  if (strncmp(cmd, "handoff ", 8) == 0) {
    struct sockaddr_un a = {.sun_family = AF_UNIX};
    const char *path = cmd + 8;
    int s = strlen(path) < sizeof a.sun_path ? socket(AF_UNIX, SOCK_STREAM, 0) : -1;
    if (s >= 0) memcpy(a.sun_path, path, strlen(path) + 1);
    if (s < 0 || connect(s, (struct sockaddr *)&a, sizeof a) != 0) {
      if (s >= 0) close(s);
      dev_reply(fd, "error can't reach the copy\n");
      return 1;
    }
    int n = dev_list_fds(dev_fds, 0);
    for (int i = 0; i < n; i++) {
      if (dev_fds[i] == s) continue;
      int flags = fcntl(dev_fds[i], F_GETFD);
      int32_t msg[2] = {dev_fds[i], flags >= 0 && (flags & FD_CLOEXEC)};
      char cbuf[CMSG_SPACE(sizeof(int))];
      memset(cbuf, 0, sizeof cbuf);
      struct iovec io = {msg, sizeof msg};
      struct msghdr m;
      memset(&m, 0, sizeof m);
      m.msg_iov = &io;
      m.msg_iovlen = 1;
      m.msg_control = cbuf;
      m.msg_controllen = sizeof cbuf;
      struct cmsghdr *h = CMSG_FIRSTHDR(&m);
      h->cmsg_level = SOL_SOCKET;
      h->cmsg_type = SCM_RIGHTS;
      h->cmsg_len = CMSG_LEN(sizeof(int));
      memcpy(CMSG_DATA(h), &dev_fds[i], sizeof(int));
      if (sendmsg(s, &m, 0) < 0) continue;
    }
    int32_t end[2] = {-1, 0};
    write_all(s, (const char *)end, sizeof end);
    char k;
    int got = read(s, &k, 1) == 1;
    close(s);
    if (!got) {
      dev_reply(fd, "error the copy didn't take the files\n");
      return 1;
    }
    out_flush();
    dev_reply(fd, "ok\n");
    _exit(0);
  }
  return 0;
}

static void *dev_agent(void *arg) {
  int fd = (int)(intptr_t)arg;
  dev_is_agent = 1;
  Buf line = {0};
  for (;;) {
    line.len = 0;
    for (;;) {
      char c;
      ssize_t n = read(fd, &c, 1);
      if (n <= 0) {
        // `rain dev` went away: so does the program.
        _exit(0);
      }
      if (c == '\n') break;
      buf_add(&line, &c, 1);
    }
    buf_add(&line, "", 1);
    if (strncmp(line.ptr, "load ", 5) == 0) {
      if (dlopen(line.ptr + 5, RTLD_NOW | RTLD_GLOBAL)) {
        write_all(fd, "ok\n", 3);
      } else {
        const char *e = dlerror();
        write_all(fd, "error ", 6);
        write_all(fd, e ? e : "dlopen failed", strlen(e ? e : "dlopen failed"));
        write_all(fd, "\n", 1);
      }
    } else if (strncmp(line.ptr, "diagnostics ", 12) == 0) {
      size_t len = (size_t)strtoull(line.ptr + 12, 0, 10);
      char *p = malloc(len ? len : 1);
      if (!p || !dev_read_full(fd, p, len)) _exit(0);
      pthread_mutex_lock(&dev_diags_lock);
      free(dev_diags);
      dev_diags = p;
      dev_diags_len = len;
      pthread_mutex_unlock(&dev_diags_lock);
      write_all(fd, "ok\n", 3);
    } else if (strncmp(line.ptr, "swaps ", 6) == 0) {
      __atomic_store_n(&dev_swaps, (int64_t)atoll(line.ptr + 6), __ATOMIC_RELEASE);
      write_all(fd, "ok\n", 3);
    } else if (!dev_loader(fd, line.ptr) && !dev_inspect(fd, line.ptr) &&
               !dev_snapshots(fd, line.ptr)) {
      write_all(fd, "error unknown command\n", 22);
    }
  }
  return 0;
}

static void dev_start_agent(int fd) {
  dev_socket = fd;
  pthread_t t;
  pthread_create(&t, 0, dev_agent, (void *)(intptr_t)fd);
  pthread_detach(t);
}

static void dev_start(void) {
  if (!getenv("RAIN_DEV_SOCKET")) return;
  out_lines = 1;
  dev_on = 1;
  int fd = dev_connect();
  if (fd < 0) {
    write_all(2, "rain: can't reach rain dev\n", 27);
    _exit(1);
  }
  dev_hello(fd, "live");
  dev_start_agent(fd);
}
#endif

#ifndef RAIN_LIBRARY
#if !RAIN_ONE_THREAD
// A program started with standard input, output or error closed gets
// /dev/null there, as Rust's std (and Go's, for setuid programs) does:
// otherwise the first descriptor it made took the number, and `puts`, or
// a panic report on standard error, went into that file or socket
// (Go's CVE-2023-29403). Without /dev/null it can't
// run safely, so it stops.
static void std_fds_open(void) {
  for (int fd = 0; fd < 3; fd++) {
    if (fcntl(fd, F_GETFD) != -1 || errno != EBADF) continue;
    int n = open("/dev/null", O_RDWR);
    if (n < 0) abort();
    if (n != fd) {
      if (dup2(n, fd) < 0) abort();
      close(n);
    }
  }
}
#endif

#if RAIN_WINDOWS
// `argv` in UTF-8, from the command line's UTF-16: `main`'s own is in the
// system's code page, and MinGW expands `*` and `?` in it, which programs
// on Windows expect to do themselves.
static int win_args(char ***argv) {
  _configure_wide_argv(_crt_argv_unexpanded_arguments);
  int argc = *__p___argc();
  wchar_t **wide = *__p___wargv();
  char **out = calloc((size_t)argc + 1, sizeof *out);
  if (!out) out_of_memory();
  for (int i = 0; i < argc; i++)
    if (!(out[i] = win_utf8(wide[i]))) out_of_memory();
  *argv = out;
  return argc;
}

static void win_bad_parameter(const wchar_t *what, const wchar_t *function, const wchar_t *file,
                              unsigned line, uintptr_t reserved) {
  (void)what, (void)function, (void)file, (void)line, (void)reserved;
}

static unsigned __stdcall win_main(void *arg) {
  run_main(arg);
  return 0;
}
#endif

int main(int argc, char **argv) {
#if RAIN_WINDOWS
  // Bytes as written: no `\r\n` for `\n`.
  for (int fd = 0; fd < 3; fd++) _setmode(fd, _O_BINARY);
  // A closed or made-up descriptor is an error (EBADF), not the end of the
  // program, which is what the C runtime makes of it.
  _set_invalid_parameter_handler(win_bad_parameter);
  argc = win_args(&argv);
#elif !RAIN_WASM
  std_fds_open();
#endif
  os_argc = argc;
  os_argv = argv;
  // Read now: when main returns, detached fibers may still be setting
  // variables on other threads.
  int check_leaks = getenv("RAIN_CHECK_LEAKS") != 0;
  int alloc_stats = getenv("RAIN_ALLOC_STATS") != 0;
  // This thread frees constants for the leak check.
  register_counter();
#if RAIN_ONE_THREAD
#if RAIN_WINDOWS
  // Room for 10,000 calls, as below: 1 GiB of addresses, whose memory
  // Windows commits as it's used.
  HANDLE t = (HANDLE)_beginthreadex(0, 1u << 30, win_main, 0, STACK_SIZE_PARAM_IS_A_RESERVATION, 0);
  if (t) WaitForSingleObject(t, INFINITE);
  else run_main(0);
#else
  // One thread, whose stack the linker sizes (`-z stack-size`).
  run_main(0);
#endif
  out_flush();
  if (check_leaks) {
#else
  // A write to a closed connection fails with an error instead.
  signal(SIGPIPE, SIG_IGN);
  if (getenv("RAIN_TEST_SERVER")) test_server();
  dev_start();
  // Rain's call depth limit (10000) needs more than the default stack in
  // unoptimized code, so the program runs on a thread with a large one.
  pthread_attr_t attr;
  pthread_attr_init(&attr);
  pthread_attr_setstacksize(&attr, (size_t)1 << 30);
  pthread_t t;
  if (pthread_create(&t, &attr, run_main, 0) != 0) {
    run_main(0);
  } else {
    pthread_join(t, 0);
  }
  out_flush();
  if (check_leaks) {
    // Let workers finish freeing what their last fibers left (briefly:
    // detached fibers may still be running).
    for (int i = 0; i < 200; i++) {
      int n = __atomic_load_n(&nthreads, __ATOMIC_SEQ_CST);
      if (__atomic_load_n(&idle_threads, __ATOMIC_SEQ_CST) >= n - 1) break;
      sleep_ns(1000000);
    }
#endif
    while (exit_count > 0) exit_fns[--exit_count]();
  }
  int64_t live = live_allocations();
  if (alloc_stats) {
    char t1[96];
    int k = snprintf(t1, sizeof t1, "rain: %lld allocation(s)\n", (long long)total_allocations());
    write_all(2, t1, (size_t)k);
  }
  if (check_leaks && live != 0) {
    char t2[96];
    int k = snprintf(t2, sizeof t2, "rain: %lld allocation(s) not freed at exit\n",
                     (long long)live);
    write_all(2, t2, (size_t)k);
    return 1;
  }
  return 0;
}
#endif
