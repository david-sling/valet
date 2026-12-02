// Running one command as administrator on macOS, after the person approved it with Touch ID.
//
// Valet asks macOS for an administrator's password with the system's own prompt (osascript's `do shell script ... with
// administrator privileges`), which starts a second copy of Valet as root: `valet --run-elevated <socket> <pid> <hash>`.
// The helper connects back over a Unix socket in a folder only the person can open, checks the socket is served by that
// Valet process, reads the one command, and runs it only if it hashes to what Valet put on its command line. The command
// runs in its own process group with the usual CPU and file-size limits; Valet closing the socket (Stop, the time limit,
// or quitting) kills the whole group. Valet checks the other end of the socket is root running this same program.
//
// What the group can't hold: root can start work macOS runs outside it, such as a launch daemon, and a process that
// calls setsid leaves the group. That is why this is critical risk and confirmed every time.

use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use tokio_util::sync::CancellationToken;

use super::helper::{finish, forward, read_frames, read_request, request_bytes, Request, HELPER_FLAG, STDERR, STDOUT};
use super::{environment, Ran, CPU_SECONDS, WALL_LIMIT};
use crate::types::Grant;

const FILE_BYTES: libc::rlim_t = 2 * 1024 * 1024 * 1024;
// Long enough to type a password; the person has already said yes in Valet
const PROMPT_WAIT: Duration = Duration::from_secs(120);
const DIR_PREFIX: &str = "valet-admin-";
const SOCKET: &str = "s";

const SCRIPT: [&str; 7] = [
    "on run argv",
    "set cmd to quoted form of item 1 of argv",
    "repeat with i from 2 to 5",
    "set cmd to cmd & \" \" & quoted form of item i of argv",
    "end repeat",
    "do shell script cmd with prompt (item 6 of argv) with administrator privileges",
    "end run",
];

static RUNS: AtomicU64 = AtomicU64::new(0);

fn hash(body: &[u8]) -> String {
    hex::encode(Sha256::digest(body))
}

fn path_of(pid: i32) -> Result<PathBuf, String> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr() as _, buf.len() as u32) };
    if n <= 0 {
        return Err("Couldn't find the program on the other end.".into());
    }
    buf.truncate(n as usize);
    Ok(PathBuf::from(String::from_utf8_lossy(&buf).into_owned()))
}

fn same_program(pid: i32) -> bool {
    let me = std::env::current_exe().and_then(std::fs::canonicalize);
    let them = path_of(pid).and_then(|p| std::fs::canonicalize(p).map_err(|e| e.to_string()));
    matches!((me, them), (Ok(a), Ok(b)) if a == b)
}

fn peer_pid(fd: i32) -> Option<i32> {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    let ok = unsafe { libc::getsockopt(fd, libc::SOL_LOCAL, libc::LOCAL_PEERPID, &mut pid as *mut _ as _, &mut len) } == 0;
    (ok && pid > 0).then_some(pid)
}

fn peer_uid(fd: i32) -> Option<libc::uid_t> {
    let (mut uid, mut gid) = (0, 0);
    (unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } == 0).then_some(uid)
}

// ---- Valet's side ----

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn declined(stderr: &str) -> Ran {
    if stderr.contains("(-128)") {
        Ran::Declined("The person said no at the macOS administrator prompt, so the command didn't run.".into())
    } else {
        let why = stderr.trim();
        Ran::Failed(format!("macOS couldn't ask for administrator rights{}", if why.is_empty() { ".".into() } else { format!(": {why}") }))
    }
}

pub async fn run_elevated(program: &Path, argv: &[String], cwd: Option<&Path>, grants: &[Grant], tmp: &Path, stop: &CancellationToken) -> Ran {
    if argv.iter().any(|a| a.contains('\0')) {
        return Ran::Failed("An argument contains a NUL character, which macOS can't pass to a program.".into());
    }
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => return Ran::Failed(format!("Couldn't find Valet's own program: {e}")),
    };
    let n = RUNS.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("{DIR_PREFIX}{}-{n}", std::process::id()));
    if let Err(e) = std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        return Ran::Failed(format!("Couldn't prepare to run the command as administrator: {e}"));
    }
    let folder = Folder(dir);
    let socket = folder.0.join(SOCKET);
    let listener = match UnixListener::bind(&socket) {
        Ok(l) => l,
        Err(e) => return Ran::Failed(format!("Couldn't prepare to run the command as administrator: {e}")),
    };

    let request = Request { program: program.to_path_buf(), argv: argv.to_vec(), cwd: cwd.unwrap_or(tmp).to_path_buf(), env: environment(grants, tmp) };
    let body = match serde_json::to_vec(&request) {
        Ok(b) => b,
        Err(e) => return Ran::Failed(e.to_string()),
    };
    let prompt = format!("Valet is running a command you approved as administrator:\n\n{}", crate::needs::literal(argv));
    let mut osa = tokio::process::Command::new("/usr/bin/osascript");
    for line in SCRIPT {
        osa.arg("-e").arg(line);
    }
    osa.arg(&exe).arg(HELPER_FLAG).arg(&socket).arg(std::process::id().to_string()).arg(hash(&body)).arg(prompt);
    osa.env_clear().stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut osa = match osa.spawn() {
        Ok(c) => c,
        Err(e) => return Ran::Failed(format!("macOS couldn't ask for administrator rights: {e}")),
    };
    let mut osa_err = osa.stderr.take();

    let accepted = tokio::select! {
        a = listener.accept() => a.ok().map(|(s, _)| s),
        _ = osa.wait() => {
            let mut text = String::new();
            if let Some(e) = osa_err.as_mut() {
                let _ = e.read_to_string(&mut text).await;
            }
            return declined(&text);
        }
        _ = tokio::time::sleep(PROMPT_WAIT) => {
            return Ran::Failed("Nobody answered the macOS administrator prompt, so the command didn't run.".into());
        }
        _ = stop.cancelled() => return Ran::Stopped,
    };
    drop(listener);
    let Some(mut stream) = accepted else {
        return Ran::Failed("Valet's administrator helper didn't connect, so the command didn't run.".into());
    };
    let fd = stream.as_raw_fd();
    if peer_uid(fd) != Some(0) || !peer_pid(fd).is_some_and(same_program) {
        return Ran::Failed("Something other than Valet's administrator helper answered, so the command didn't run.".into());
    }
    if stream.write_all(&request_bytes(&body)).await.is_err() {
        return Ran::Failed("Valet lost touch with its administrator helper before the command started.".into());
    }

    let read = tokio::select! {
        r = read_frames(&mut stream) => r,
        _ = tokio::time::sleep(WALL_LIMIT) => return Ran::Failed("The command ran for 5 minutes and was stopped.".into()),
        _ = stop.cancelled() => return Ran::Stopped,
    };
    drop(stream);
    let _ = tokio::time::timeout(Duration::from_secs(5), osa.wait()).await;
    let (stdout, stderr, done) = match read {
        Ok(r) => r,
        Err(e) => return Ran::Failed(e),
    };
    if let Some(e) = done.error {
        return Ran::Failed(e);
    }
    let Some(code) = done.exit_code else {
        return Ran::Failed("The command ran for 5 minutes and was stopped.".into());
    };
    let truncated = stdout.truncated || stderr.truncated;
    let stdout = String::from_utf8_lossy(&stdout.kept).into_owned();
    let stderr = String::from_utf8_lossy(&stderr.kept).into_owned();
    Ran::Done(json!({ "exit_code": code, "stdout": stdout, "stderr": stderr, "truncated": truncated }))
}

// ---- The helper's side, in the copy running as root ----

fn served_by_valet(stream: &UnixStream, expected: i32) -> Result<(), String> {
    match peer_pid(stream.as_raw_fd()) {
        Some(pid) if pid == expected && same_program(pid) => Ok(()),
        _ => Err("The socket isn't served by Valet.".into()),
    }
}

fn valid_socket(path: &Path) -> bool {
    path.is_absolute()
        && path.file_name().is_some_and(|n| n == SOCKET)
        && path.parent().and_then(Path::file_name).and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(DIR_PREFIX))
}

fn kill_group(pgid: i32) {
    if pgid > 0 {
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
    }
}

// Runs the request and reports how it ended; whoever holds `ctl` stops it by closing it, and `lost` runs after that
pub(super) fn run_request(req: Request, ctl: &UnixStream, out: &Arc<Mutex<UnixStream>>, lost: fn()) -> Result<Option<i32>, String> {
    if req.argv.is_empty() {
        return Err("The command is empty.".into());
    }
    let mut cmd = std::process::Command::new(&req.program);
    cmd.args(&req.argv[1..]).env_clear().envs(req.env).current_dir(&req.cwd);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    unsafe {
        cmd.pre_exec(|| {
            let cpu = libc::rlimit { rlim_cur: CPU_SECONDS as libc::rlim_t, rlim_max: CPU_SECONDS as libc::rlim_t };
            let fsize = libc::rlimit { rlim_cur: FILE_BYTES, rlim_max: FILE_BYTES };
            let core = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            libc::setrlimit(libc::RLIMIT_CPU, &cpu);
            libc::setrlimit(libc::RLIMIT_FSIZE, &fsize);
            libc::setrlimit(libc::RLIMIT_CORE, &core);
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't start the program: {e}"))?;
    let pgid = child.id() as i32;
    let readers = [
        forward(child.stdout.take().ok_or("The program has no output.")?, STDOUT, out.clone()),
        forward(child.stderr.take().ok_or("The program has no output.")?, STDERR, out.clone()),
    ];
    let mut watch = ctl.try_clone().map_err(|e| e.to_string())?;
    let ended = Arc::new(AtomicBool::new(false));
    let seen = ended.clone();
    std::thread::spawn(move || {
        let mut b = [0u8; 1];
        let _ = watch.read(&mut b);
        // once the command has ended and its group is gone, the id may belong to someone else
        if !seen.load(Ordering::SeqCst) {
            kill_group(pgid);
        }
        lost();
    });
    let status = child.wait().map_err(|e| e.to_string())?;
    kill_group(pgid);
    ended.store(true, Ordering::SeqCst);
    // a process that left the group can hold the output open; it isn't waited for
    let until = Instant::now() + Duration::from_secs(2);
    while readers.iter().any(|r| !r.is_finished()) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    match status.signal() {
        Some(libc::SIGXFSZ) => Err("The command tried to write a file larger than 2 GB, Valet's limit, and was stopped.".into()),
        Some(libc::SIGXCPU) => Err("The command used 5 minutes of CPU time, Valet's limit, and was stopped.".into()),
        _ => Ok(Some(status.code().unwrap_or(-1))),
    }
}

fn serve(ctl: &mut UnixStream, out: &Arc<Mutex<UnixStream>>, expected: &str) -> Result<Option<i32>, String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("macOS didn't give the command administrator rights, so it didn't run.".into());
    }
    let body = read_request(ctl)?;
    if hash(&body) != expected {
        return Err("The command Valet sent isn't the one the person approved, so it didn't run.".into());
    }
    let req: Request = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    run_request(req, ctl, out, || std::process::exit(1))
}

// The entry point of the copy running as root: `valet --run-elevated <socket> <valet's process id> <request hash>`
pub fn helper_main(args: &[String]) -> i32 {
    let [_, flag, socket, pid, expected] = args else { return 2 };
    let socket = Path::new(socket);
    if flag != HELPER_FLAG || !valid_socket(socket) || expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return 2;
    }
    let Ok(pid) = pid.parse::<i32>() else { return 2 };
    let Ok(mut ctl) = UnixStream::connect(socket) else { return 1 };
    if served_by_valet(&ctl, pid).is_err() {
        return 1;
    }
    let Ok(out) = ctl.try_clone() else { return 1 };
    let out = Arc::new(Mutex::new(out));
    finish(&out, serve(&mut ctl, &out, &expected.to_ascii_lowercase()));
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::helper::read_frames;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_helper_runs_only_when_started_as_the_helper() {
        let h = "a".repeat(64);
        assert_eq!(helper_main(&args(&["valet"])), 2);
        assert_eq!(helper_main(&args(&["valet", HELPER_FLAG, "/tmp/elsewhere/s", "1", &h])), 2);
        assert_eq!(helper_main(&args(&["valet", HELPER_FLAG, "/tmp/valet-admin-1-0/s", "not-a-pid", &h])), 2);
        assert_eq!(helper_main(&args(&["valet", HELPER_FLAG, "/tmp/valet-admin-1-0/s", "1", "short"])), 2);
        assert_eq!(helper_main(&args(&["valet", HELPER_FLAG, "/tmp/valet-admin-none-0/s", "1", &h])), 1, "no socket, nothing runs");
    }

    #[test]
    fn the_helper_refuses_a_socket_valet_does_not_serve() {
        let (a, _b) = UnixStream::pair().unwrap();
        assert!(served_by_valet(&a, std::process::id() as i32 + 1).is_err());
        served_by_valet(&a, std::process::id() as i32).unwrap();
    }

    #[test]
    fn the_helper_runs_nothing_without_root() {
        let (mut a, b) = UnixStream::pair().unwrap();
        let out = Arc::new(Mutex::new(b.try_clone().unwrap()));
        let r = serve(&mut a, &out, &"0".repeat(64));
        assert!(r.unwrap_err().contains("administrator rights"));
    }

    fn request(argv: &[&str]) -> Request {
        Request { program: PathBuf::from(argv[0]), argv: args(argv), cwd: std::env::temp_dir(), env: vec![("PATH".into(), "/usr/bin:/bin".into())] }
    }

    #[tokio::test]
    async fn output_and_the_exit_code_come_back_in_frames() {
        let (valet, helper) = UnixStream::pair().unwrap();
        let out = Arc::new(Mutex::new(helper.try_clone().unwrap()));
        let ran = std::thread::spawn(move || {
            let r = run_request(request(&["/bin/sh", "-c", "echo out; echo err >&2; exit 3"]), &helper, &out, || {});
            finish(&out, r);
        });
        valet.set_nonblocking(true).unwrap();
        let mut valet = tokio::net::UnixStream::from_std(valet).unwrap();
        let (stdout, stderr, done) = read_frames(&mut valet).await.unwrap();
        ran.join().unwrap();
        assert_eq!((stdout.kept.as_slice(), stderr.kept.as_slice(), done.exit_code), (&b"out\n"[..], &b"err\n"[..], Some(3)));
    }

    #[test]
    fn closing_the_socket_kills_the_whole_group() {
        let (valet, helper) = UnixStream::pair().unwrap();
        let out = Arc::new(Mutex::new(helper.try_clone().unwrap()));
        let marker = format!("61.{}", std::process::id());
        let script = format!("/bin/sleep {marker}1 & /bin/sleep {marker}2");
        let started = Instant::now();
        let ran = std::thread::spawn(move || run_request(request(&["/bin/sh", "-c", &script]), &helper, &out, || {}));
        std::thread::sleep(Duration::from_millis(300));
        drop(valet);
        ran.join().unwrap().unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        let left = std::process::Command::new("/usr/bin/pgrep").args(["-f", &marker]).output().unwrap();
        assert!(!left.status.success(), "a process the command started outlived the stop");
    }
}
