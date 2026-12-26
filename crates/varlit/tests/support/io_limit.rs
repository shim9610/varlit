//! Real write failures at a chosen byte, without a hook in the library.
//!
//! `RLIMIT_FSIZE` stops a write at an exact file offset: a write that crosses
//! the limit stores the bytes before it, and one that starts at or past it
//! stores nothing. Linux applies that to a write below the end of the file
//! too, so an in-place overwrite can be cut at any byte. With `SIGXFSZ`
//! ignored the write fails with `EFBIG`; with its default action the process
//! dies there.
//!
//! The limit belongs to the process, so every use runs in a child process
//! that runs one test and nothing else: see [`isolated`] and [`killed`].
#![allow(dead_code)]

use std::ffi::{c_int, c_ulong};
use std::path::Path;
use std::process::{Command, Output};

const ROLE: &str = "VARLIT_IO_LIMIT_CHILD";
const DONE: &str = "io-limit child finished";

const RLIMIT_FSIZE: c_int = 1;
const RLIMIT_CORE: c_int = 4;
pub const SIGXFSZ: c_int = 25;
pub const EFBIG: i32 = 27;
const SIG_DFL: usize = 0;
const SIG_IGN: usize = 1;

unsafe extern "C" {
    fn getrlimit(resource: c_int, limit: *mut [c_ulong; 2]) -> c_int;
    fn setrlimit(resource: c_int, limit: *const [c_ulong; 2]) -> c_int;
    fn signal(signal: c_int, handler: usize) -> usize;
}

fn soft_limit(resource: c_int, value: c_ulong) -> [c_ulong; 2] {
    let mut previous = [0; 2];
    // SAFETY: both pointers name a live `rlimit`-shaped pair for the call.
    unsafe {
        assert_eq!(getrlimit(resource, &raw mut previous), 0);
        assert_eq!(setrlimit(resource, &raw const *&[value, previous[1]]), 0);
    }
    previous
}

fn child(test: &str, role: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().expect("locate the test executable"));
    command
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(ROLE, role);
    command
}

fn text(output: &Output) -> String {
    format!(
        "{}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Runs `body` in a child process that runs only the test named `test`, with
/// `SIGXFSZ` ignored. The test calls this and does nothing else.
pub fn isolated(test: &str, body: impl FnOnce()) {
    if std::env::var(ROLE).as_deref() == Ok(test) {
        // SAFETY: changes one signal's action in this disposable process.
        unsafe { signal(SIGXFSZ, SIG_IGN) };
        body();
        println!("{DONE}");
        return;
    }
    let output = child(test, test).output().expect("run the child");
    let text = text(&output);
    assert!(output.status.success() && text.contains(DONE), "{text}");
    // What the child measured, for `--nocapture`.
    println!("{}", String::from_utf8_lossy(&output.stdout));
}

/// Fails every write of this process at file offset `bytes` until dropped.
pub struct FileLimit([c_ulong; 2]);

impl FileLimit {
    #[allow(clippy::useless_conversion)] // `c_ulong` is 32 bits on some targets.
    pub fn at(bytes: u64) -> Self {
        Self(soft_limit(
            RLIMIT_FSIZE,
            bytes.try_into().expect("the limit fits"),
        ))
    }
}

impl Drop for FileLimit {
    fn drop(&mut self) {
        // SAFETY: the pointer names a live `rlimit`-shaped pair for the call.
        assert_eq!(unsafe { setrlimit(RLIMIT_FSIZE, &raw const self.0) }, 0);
    }
}

/// Runs `body` with every write stopped at file offset `bytes`.
pub fn limited<T>(bytes: u64, body: impl FnOnce() -> T) -> T {
    let _limit = FileLimit::at(bytes);
    body()
}

/// In the child of [`killed`]: from here on, a write that reaches file offset
/// `bytes` ends the process.
pub fn die_at(bytes: u64) {
    soft_limit(RLIMIT_CORE, 0);
    // SAFETY: restores one signal's default action in this process. An
    // ignored signal stays ignored across `exec`, so it is set here.
    unsafe { signal(SIGXFSZ, SIG_DFL) };
    std::mem::forget(FileLimit::at(bytes));
}

/// The arguments [`killed`] passed, when this process is its child.
pub fn kill_arguments() -> Option<Vec<String>> {
    let role = std::env::var(ROLE).ok()?;
    Some(
        role.strip_prefix("kill\n")?
            .lines()
            .map(str::to_owned)
            .collect(),
    )
}

/// Runs the test named `test` in a child, which reads `arguments` through
/// [`kill_arguments`] and calls [`die_at`]. `true` when a write killed it,
/// `false` when it finished; anything else is a failure.
pub fn killed(test: &str, arguments: &[&str]) -> bool {
    use std::os::unix::process::ExitStatusExt;
    let role = format!("kill\n{}", arguments.join("\n"));
    let output = child(test, &role).output().expect("run the child");
    if output.status.signal() == Some(SIGXFSZ) {
        return true;
    }
    assert!(output.status.success(), "{}", text(&output));
    false
}

/// Whether `error` is, or wraps, the kernel's refusal of a write at the limit.
pub fn is_efbig(error: &varlit::Error) -> bool {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(error) = source {
        if let Some(varlit::Error::Io(io)) = error.downcast_ref::<varlit::Error>()
            && io.raw_os_error() == Some(EFBIG)
        {
            return true;
        }
        if let Some(io) = error.downcast_ref::<std::io::Error>()
            && io.raw_os_error() == Some(EFBIG)
        {
            return true;
        }
        source = error.source();
    }
    false
}

/// The file a writer dying mid-write leaves: `after` up to byte `cut`,
/// `before` from there.
pub fn torn(before: &[u8], after: &[u8], cut: usize) -> Vec<u8> {
    let mut bytes = after[..cut].to_vec();
    bytes.extend_from_slice(&before[cut..]);
    bytes
}

/// The rewrite temps beside `path`.
pub fn rewrite_temps(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(directory)
        .expect("list the directory")
        .map(|entry| entry.expect("directory entry").file_name())
        .map(|name| name.into_string().expect("a test file name"))
        .filter(|name| name.contains(".rewrite."))
        .collect();
    names.sort();
    names
}
