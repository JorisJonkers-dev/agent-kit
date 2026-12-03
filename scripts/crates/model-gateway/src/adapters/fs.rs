use crate::ports::{Appender, Directory, FileStamp, Files, FsError};
use crate::text::{join, resolve};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};

/// The real file system. A relative path is read against `cwd`, the working directory the command runs in.
pub struct SystemFiles {
    pub cwd: String,
}

/// The errno numbers that differ between Linux and macOS.
#[cfg(target_os = "macos")]
const NUMBERS: (i32, i32, i32) = (63, 66, 62);
#[cfg(not(target_os = "macos"))]
const NUMBERS: (i32, i32, i32) = (36, 39, 40);
pub const ENAMETOOLONG: i32 = NUMBERS.0;
pub const ENOTEMPTY: i32 = NUMBERS.1;
pub const ELOOP: i32 = NUMBERS.2;

/// The errno numbers the gateway can meet, with the code and the words Node gives them.
const ERRORS: [(i32, &str, &str); 11] = [
    (1, "EPERM", "operation not permitted"),
    (2, "ENOENT", "no such file or directory"),
    (13, "EACCES", "permission denied"),
    (17, "EEXIST", "file already exists"),
    (20, "ENOTDIR", "not a directory"),
    (21, "EISDIR", "illegal operation on a directory"),
    (28, "ENOSPC", "no space left on device"),
    (30, "EROFS", "read-only file system"),
    (ENAMETOOLONG, "ENAMETOOLONG", "name too long"),
    (ENOTEMPTY, "ENOTEMPTY", "directory not empty"),
    (ELOOP, "ELOOP", "too many symbolic links encountered"),
];

/// The error as Node words it: `ENOENT: no such file or directory, open '<path>'`.
pub fn fail(error: &std::io::Error, syscall: &str, path: Option<&str>) -> FsError {
    let (code, text) = error
        .raw_os_error()
        .and_then(|number| ERRORS.iter().find(|(value, _, _)| *value == number))
        .map_or(("UNKNOWN", "unknown error"), |(_, code, text)| (*code, *text));
    let place = path.map(|path| format!(" '{path}'")).unwrap_or_default();
    FsError { code: code.to_string(), message: format!("{code}: {text}, {syscall}{place}") }
}

/// An I/O failure worded as Node words it, for the call `syscall` made on `path`.
pub(crate) fn io_at<T>(result: std::io::Result<T>, syscall: &str, path: &str) -> Result<T, FsError> {
    result.map_err(|error| fail(&error, syscall, Some(path)))
}

/// A temporary file name beside `path`, as `writeFileAtomic` makes one: twelve hex digits and `.tmp`.
fn temporary_name(path: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let random = RandomState::new().build_hasher().finish() ^ COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{path}.{:012x}.tmp", random & 0xffff_ffff_ffff)
}

/// The six letters or digits `mkdtemp` ends a name with.
fn random_letters() -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut random = RandomState::new().build_hasher().finish() ^ COUNTER.fetch_add(1, Ordering::Relaxed);
    (0..6)
        .map(|_| {
            let letter = ALPHABET[(random % ALPHABET.len() as u64) as usize];
            random /= ALPHABET.len() as u64;
            char::from(letter)
        })
        .collect()
}

impl Files for SystemFiles {
    fn read_text(&self, path: &str) -> Result<String, FsError> {
        let mut file = std::fs::File::open(resolve(&self.cwd, path)).map_err(|error| fail(&error, "open", Some(path)))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(|error| fail(&error, "read", None))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Writes a temporary file beside the target, then renames it over it, so a reader sees the old file or the new one
    /// and never half of either. A failed write removes its temporary file.
    fn write_atomic(&self, path: &str, content: &str) -> Result<(), FsError> {
        let target = resolve(&self.cwd, path);
        let temporary = temporary_name(&target);
        let result = write_then_rename(&temporary, &target, content);
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }

    fn mkdir_all(&self, path: &str) -> Result<(), FsError> {
        std::fs::create_dir_all(resolve(&self.cwd, path)).map_err(|error| fail(&error, "mkdir", Some(path)))
    }

    fn mkdir_private(&self, path: &str) -> Result<(), FsError> {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(resolve(&self.cwd, path)).map_err(|error| fail(&error, "mkdir", Some(path)))
    }

    fn create_exclusive(&self, path: &str) -> Result<bool, FsError> {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(resolve(&self.cwd, path)) {
            Ok(_) => Ok(true),
            Err(error) if error.raw_os_error() == Some(17) => Ok(false),
            Err(error) => Err(fail(&error, "open", Some(path))),
        }
    }

    fn remove_file(&self, path: &str) -> Result<(), FsError> {
        match std::fs::remove_file(resolve(&self.cwd, path)) {
            Ok(()) => Ok(()),
            Err(error) if error.raw_os_error() == Some(2) => Ok(()),
            Err(error) => Err(fail(&error, "unlink", Some(path))),
        }
    }

    fn modified_ms(&self, path: &str) -> Option<i64> {
        let modified = std::fs::metadata(resolve(&self.cwd, path)).ok()?.modified().ok()?;
        Some(modified.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as i64)
    }

    fn exists(&self, path: &str) -> Result<bool, FsError> {
        match std::fs::metadata(resolve(&self.cwd, path)) {
            Ok(_) => Ok(true),
            Err(error) if matches!(error.raw_os_error(), Some(2) | Some(20)) => Ok(false),
            Err(error) => Err(fail(&error, "access", Some(path))),
        }
    }

    fn append(&self, path: &str, content: &str) -> Result<(), FsError> {
        open_append_file(&resolve(&self.cwd, path), path)?.append(content)
    }

    fn open_append(&self, path: &str) -> Result<Box<dyn Appender>, FsError> {
        Ok(Box::new(open_append_file(&resolve(&self.cwd, path), path)?))
    }

    fn open_dir(&self, path: &str) -> Result<Box<dyn Directory>, FsError> {
        Ok(Box::new(NoFollowDir::open(&resolve(&self.cwd, path))?))
    }

    fn stamp(&self, path: &str) -> Option<FileStamp> {
        use std::os::unix::fs::MetadataExt;
        let real = std::fs::canonicalize(resolve(&self.cwd, path)).ok()?;
        let meta = std::fs::metadata(&real).ok()?;
        let bytes = std::fs::read(&real).ok()?;
        Some(FileStamp {
            realpath: real.to_string_lossy().into_owned(),
            ctime_ms: meta.ctime() as f64 * 1e3 + meta.ctime_nsec() as f64 / 1e6,
            ino: meta.ino() as f64,
            sha256: crate::sha256::sha256_hex(&bytes),
            size: meta.size() as f64,
        })
    }

    fn write_private(&self, path: &str, content: &str) -> Result<(), FsError> {
        use std::os::unix::fs::DirBuilderExt;
        let target = resolve(&self.cwd, path);
        let directory = crate::text::dirname(&target).to_string();
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&directory).map_err(|error| fail(&error, "mkdir", Some(&directory)))?;
        let temporary = temporary_name(&target);
        let result = write_new_then_rename(&temporary, &target, content, 0o600);
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }

    /// `mkdir -p` of the file's directory, then the file itself, in place: what `writeFile` does.
    fn write_text(&self, path: &str, content: &str) -> Result<(), FsError> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let target = resolve(&self.cwd, path);
        let directory = crate::text::dirname(&target).to_string();
        std::fs::create_dir_all(&directory).map_err(|error| fail(&error, "mkdir", Some(&directory)))?;
        // A link at the name is refused, not written through: a directory a delegate can write may hold one.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&target)
            .map_err(|error| fail(&error, "open", Some(path)))?;
        io_at(file.write_all(content.as_bytes()), "write", path)
    }

    /// `mkdtemp`: the directory is made at once, so two callers never get the same one (a name taken is an error, which
    /// six random characters make as unlikely as `mkdtemp`'s own retry makes it).
    fn temp_dir(&self, parent: &str, prefix: &str) -> Result<String, FsError> {
        let base = join(&[&resolve(&self.cwd, parent), prefix]);
        let candidate = format!("{base}{}", random_letters());
        { use std::os::unix::fs::DirBuilderExt; std::fs::DirBuilder::new().mode(0o700).create(&candidate) }.map(|()| candidate).map_err(|error| fail(&error, "mkdtemp", Some(&format!("{base}XXXXXX"))))
    }

    fn remove(&self, path: &str) -> Result<(), FsError> {
        remove_tree(std::path::Path::new(&resolve(&self.cwd, path))).map_err(|error| fail(&error, "rm", Some(path)))
    }

    fn copy_tree(&self, from: &str, to: &str) -> Result<(), FsError> {
        copy_into(std::path::Path::new(&resolve(&self.cwd, from)), std::path::Path::new(&resolve(&self.cwd, to)), 0).map_err(|error| fail(&error, "cp", Some(from)))
    }

    fn copy_tree_confined(&self, from: &str, from_root: &str, to: &str, to_root: &str) -> Result<(), FsError> {
        let (from, from_root, to, to_root) = (resolve(&self.cwd, from), resolve(&self.cwd, from_root), resolve(&self.cwd, to), resolve(&self.cwd, to_root));
        confined_copy(std::path::Path::new(&from), std::path::Path::new(&from_root), std::path::Path::new(&to), std::path::Path::new(&to_root)).map_err(|error| fail(&error, "cp", Some(&from)))
    }

    fn canonical(&self, path: &str) -> Option<String> {
        std::fs::canonicalize(resolve(&self.cwd, path)).ok().map(|real| real.to_string_lossy().into_owned())
    }

    fn list_dir(&self, path: &str) -> Result<Vec<String>, FsError> {
        let entries = std::fs::read_dir(resolve(&self.cwd, path)).map_err(|error| fail(&error, "scandir", Some(path)))?;
        let mut names: Vec<String> = entries.flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        Ok(names)
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), FsError> {
        std::fs::rename(resolve(&self.cwd, from), resolve(&self.cwd, to)).map_err(|error| fail(&error, "rename", Some(from)))
    }

    fn size(&self, path: &str) -> Option<u64> {
        std::fs::metadata(resolve(&self.cwd, path)).ok().map(|meta| meta.len())
    }

    fn kind(&self, path: &str) -> Result<crate::ports::FileKind, FsError> {
        use crate::ports::FileKind;
        match std::fs::symlink_metadata(resolve(&self.cwd, path)) {
            Ok(meta) if meta.file_type().is_symlink() => Ok(FileKind::Symlink),
            Ok(meta) if meta.is_dir() => Ok(FileKind::Dir),
            Ok(meta) if meta.is_file() => Ok(FileKind::File),
            Ok(_) => Ok(FileKind::Other),
            Err(error) if matches!(error.raw_os_error(), Some(2 | 20)) => Ok(FileKind::Missing),
            Err(error) => Err(fail(&error, "lstat", Some(path))),
        }
    }

    fn real_path(&self, path: &str) -> Result<String, FsError> {
        io_at(std::fs::canonicalize(resolve(&self.cwd, path)), "realpath", path).map(|real| real.to_string_lossy().into_owned())
    }

    fn read_prefix(&self, path: &str, max_bytes: u64) -> Result<(String, bool), FsError> {
        let file = std::fs::File::open(resolve(&self.cwd, path)).map_err(|error| fail(&error, "open", Some(path)))?;
        let mut bytes = Vec::new();
        // One byte more than asked tells a file that ends there from one that goes on.
        io_at(file.take(max_bytes + 1).read_to_end(&mut bytes), "read", path)?;
        let cut = bytes.len() as u64 > max_bytes;
        bytes.truncate(max_bytes as usize);
        Ok((String::from_utf8_lossy(&bytes).into_owned(), cut))
    }
}

/// `rm -rf`: a path that is not there is already gone. A folder that cannot be removed for want of permission (a client
/// leaves read-only folders in its home) is made writable, inside `path` only and without following a link, and removed
/// again.
pub(crate) fn remove_tree(path: &std::path::Path) -> std::io::Result<()> {
    let kind = match std::fs::symlink_metadata(path) {
        Ok(kind) => kind,
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => return Ok(()),
        Err(error) => return Err(error),
    };
    if !kind.is_dir() {
        return std::fs::remove_file(path);
    }
    match std::fs::remove_dir_all(path) {
        Err(error) if matches!(error.raw_os_error(), Some(libc::EACCES | libc::EPERM)) => {
            make_owner_writable(path);
            std::fs::remove_dir_all(path)
        }
        other => other,
    }
}

/// Adds the owner's write permission to every file and the owner's read, write and search permission to every folder
/// under `path` (and to `path`). A link is skipped, never followed, so nothing outside `path` changes. Best effort: what
/// cannot be changed is left for the removal to report.
fn make_owner_writable(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::symlink_metadata(path) else { return };
    if meta.file_type().is_symlink() {
        return;
    }
    let mode = meta.permissions().mode() | if meta.is_dir() { 0o700 } else { 0o200 };
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    if !meta.is_dir() {
        return;
    }
    for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
        make_owner_writable(&entry.path());
    }
}

/// How deep a copied folder may go, which stops a symlink that points back at its own folder.
const COPY_DEPTH: usize = 16;

fn copy_into(from: &std::path::Path, to: &std::path::Path, depth: usize) -> std::io::Result<()> {
    if depth > COPY_DEPTH {
        return Err(std::io::Error::other("too deep"));
    }
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_into(&entry.path(), &to.join(entry.file_name()), depth + 1)?;
        }
        return Ok(());
    }
    std::fs::create_dir_all(to.parent().unwrap_or(to))?;
    std::fs::copy(from, to).map(|_| ())
}

/// Copies `from` to `to` without following a symlink, refusing a source outside `from_root` and a destination
/// outside `to_root` (both compared after their links are resolved, so a link in the path cannot lead out).
fn confined_copy(from: &std::path::Path, from_root: &std::path::Path, to: &std::path::Path, to_root: &std::path::Path) -> std::io::Result<()> {
    let escape = |what: &str, path: &std::path::Path| std::io::Error::other(format!("{what} {} is outside its directory", path.display()));
    let real_from = std::fs::canonicalize(from_root).and_then(|root| std::fs::canonicalize(from).map(|real| (root, real)))?;
    if !real_from.1.starts_with(&real_from.0) {
        return Err(escape("the source", from));
    }
    // A link as the source itself is not followed either.
    if std::fs::symlink_metadata(from)?.file_type().is_symlink() {
        return Ok(());
    }
    std::fs::create_dir_all(to_root)?;
    let parent = to.parent().unwrap_or(to);
    std::fs::create_dir_all(parent)?;
    let (root, real_parent) = (std::fs::canonicalize(to_root)?, std::fs::canonicalize(parent)?);
    if !real_parent.starts_with(&root) {
        return Err(escape("the destination", to));
    }
    let mut budget = CopyBudget { files: 0, bytes: 0 };
    copy_no_links(from, to, 0, &mut budget)
}

/// The most a confined copy takes: a planted file of an enormous size, or a tree of a million entries, fails the copy
/// instead of filling the disk.
#[cfg(not(test))]
const COPY_MAX_FILES: u64 = 20_000;
#[cfg(test)]
const COPY_MAX_FILES: u64 = 50;
const COPY_MAX_BYTES: u64 = 512 * 1024 * 1024;

struct CopyBudget {
    files: u64,
    bytes: u64,
}

fn copy_no_links(from: &std::path::Path, to: &std::path::Path, depth: usize, budget: &mut CopyBudget) -> std::io::Result<()> {
    if depth > COPY_DEPTH {
        return Err(std::io::Error::other("too deep"));
    }
    let kind = std::fs::symlink_metadata(from)?.file_type();
    if kind.is_symlink() {
        return Ok(());
    }
    // A link already at the destination is replaced, never written through.
    if std::fs::symlink_metadata(to).is_ok_and(|meta| meta.file_type().is_symlink()) {
        std::fs::remove_file(to)?;
    }
    if kind.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_no_links(&entry.path(), &to.join(entry.file_name()), depth + 1, budget)?;
        }
        return Ok(());
    }
    if kind.is_file() {
        budget.files += 1;
        budget.bytes += std::fs::symlink_metadata(from)?.len();
        if budget.files > COPY_MAX_FILES || budget.bytes > COPY_MAX_BYTES {
            return Err(std::io::Error::other("too large to keep"));
        }
        std::fs::copy(from, to)?;
    }
    Ok(())
}

/// Writes `content` to `temporary`, which is made new (never an existing file or a link, which a directory the
/// delegate can write may hold at a name it can guess), then renames it over `target`.
pub fn write_then_rename(temporary: &str, target: &str, content: &str) -> Result<(), FsError> {
    write_new_then_rename(temporary, target, content, 0o666)
}

/// [`write_then_rename`] with the mode the new file is made with (before the umask).
fn write_new_then_rename(temporary: &str, target: &str, content: &str, mode: u32) -> Result<(), FsError> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(temporary)
        .map_err(|error| fail(&error, "open", Some(temporary)))?;
    io_at(file.write_all(content.as_bytes()), "write", temporary)?;
    drop(file);
    std::fs::rename(temporary, target).map_err(|error| fail(&error, "rename", Some(&format!("{temporary}' -> '{target}"))))
}

/// A file opened to append to, once: created if it is not there, never through a link at its name, and only a
/// regular file.
pub(crate) struct AppendFile(pub(crate) std::fs::File);

fn open_append_file(path: &str, shown: &str) -> Result<AppendFile, FsError> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|error| fail(&error, "open", Some(shown)))?;
    let regular = file.metadata().is_ok_and(|meta| meta.is_file());
    if !regular {
        return Err(FsError { code: "EPERM".to_string(), message: format!("EPERM: operation not permitted, open '{shown}' (not a regular file)") });
    }
    Ok(AppendFile(file))
}

impl Appender for AppendFile {
    fn append(&mut self, content: &str) -> Result<(), FsError> {
        use std::io::Write;
        self.0.write_all(content.as_bytes()).map_err(|error| fail(&error, "write", None))
    }
}

/// A directory held by a descriptor, opened without following a link at its name. Every call is an `*at` call on
/// that descriptor, so a delegate that swaps the directory for a link (or moves it away) cannot move the gateway's
/// reads, removals and writes anywhere else.
pub(crate) struct NoFollowDir {
    pub(crate) fd: std::os::fd::OwnedFd,
    pub(crate) path: String,
    pub(crate) identity: (u64, u64),
}

impl NoFollowDir {
    fn open(path: &str) -> Result<NoFollowDir, FsError> {
        use std::os::fd::FromRawFd;
        use std::os::unix::fs::MetadataExt;
        let name = std::ffi::CString::new(path).map_err(|_| FsError { code: "EINVAL".to_string(), message: format!("EINVAL: invalid argument, open '{path}'") })?;
        // SAFETY: a NUL-terminated path and plain flags.
        let raw = unsafe { libc::open(name.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if raw < 0 {
            return Err(fail(&std::io::Error::last_os_error(), "open", Some(path)));
        }
        // SAFETY: the kernel returned a new descriptor that nothing else owns.
        let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(raw) };
        let copy = io_at(fd.try_clone(), "dup", path)?;
        let meta = io_at(std::fs::File::from(copy).metadata(), "fstat", path)?;
        Ok(NoFollowDir { fd, path: path.to_string(), identity: (meta.dev(), meta.ino()) })
    }

    fn entry(name: &str) -> Result<std::ffi::CString, FsError> {
        if name.is_empty() || name.contains('/') || name == "." || name == ".." {
            return Err(FsError { code: "EINVAL".to_string(), message: format!("EINVAL: invalid argument, '{name}' is not a name in a directory") });
        }
        std::ffi::CString::new(name).map_err(|_| FsError { code: "EINVAL".to_string(), message: "EINVAL: invalid argument".to_string() })
    }
}

impl Directory for NoFollowDir {
    fn names(&self) -> Vec<String> {
        use std::os::fd::IntoRawFd;
        let Ok(copy) = self.fd.try_clone() else { return Vec::new() };
        // SAFETY: `fdopendir` takes over the descriptor it is given (a copy), which `closedir` then closes.
        let raw = copy.into_raw_fd();
        let stream = unsafe { libc::fdopendir(raw) };
        if stream.is_null() {
            // SAFETY: `fdopendir` failed, so the copy is still ours to close.
            unsafe { libc::close(raw) };
            return Vec::new();
        }
        let mut names = Vec::new();
        // SAFETY: `stream` is a live directory stream; `readdir` returns entries valid until the next call.
        unsafe {
            libc::rewinddir(stream);
            loop {
                let entry = libc::readdir(stream);
                if entry.is_null() {
                    break;
                }
                let name = std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()).to_string_lossy().into_owned();
                if name != "." && name != ".." {
                    names.push(name);
                }
            }
            libc::closedir(stream);
        }
        names.sort();
        names
    }

    fn remove_file(&self, name: &str) -> Result<(), FsError> {
        use std::os::fd::AsRawFd;
        let entry = Self::entry(name)?;
        // SAFETY: a live directory descriptor and a NUL-terminated name.
        if unsafe { libc::unlinkat(self.fd.as_raw_fd(), entry.as_ptr(), 0) } == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) { Ok(()) } else { Err(fail(&error, "unlink", Some(name))) }
    }

    fn write_atomic(&self, name: &str, content: &str) -> Result<(), FsError> {
        use std::io::Write;
        use std::os::fd::{AsRawFd, FromRawFd};
        let target = Self::entry(name)?;
        let temporary_name = temporary_name(name);
        let temporary = Self::entry(&temporary_name)?;
        // SAFETY: a live directory descriptor, a NUL-terminated name and plain flags; the file is made new, never
        // through a link, and only its owner may read it.
        let raw = unsafe { libc::openat(self.fd.as_raw_fd(), temporary.as_ptr(), libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC, 0o600 as libc::c_uint) };
        if raw < 0 {
            return Err(fail(&std::io::Error::last_os_error(), "open", Some(&temporary_name)));
        }
        // SAFETY: the kernel returned a new descriptor that nothing else owns.
        let mut file = unsafe { std::fs::File::from_raw_fd(raw) };
        let written = io_at(file.write_all(content.as_bytes()), "write", &temporary_name);
        drop(file);
        let renamed = written.and_then(|()| {
            // SAFETY: a live directory descriptor twice and two NUL-terminated names.
            if unsafe { libc::renameat(self.fd.as_raw_fd(), temporary.as_ptr(), self.fd.as_raw_fd(), target.as_ptr()) } == 0 {
                Ok(())
            } else {
                Err(fail(&std::io::Error::last_os_error(), "rename", Some(&temporary_name)))
            }
        });
        if renamed.is_err() {
            // SAFETY: as above.
            unsafe { libc::unlinkat(self.fd.as_raw_fd(), temporary.as_ptr(), 0) };
        }
        renamed
    }

    fn intact(&self) -> bool {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(&self.path).is_ok_and(|meta| meta.is_dir() && (meta.dev(), meta.ino()) == self.identity)
    }
}
