//! Running other programs: Python's subprocess.run(capture_output=True, timeout=...) and shutil.which.
use crate::Env;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

pub struct Output {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.status.success()
    }
}

/// `shutil.which`: the first executable `name` on $PATH (or `name` itself if it has a slash).
pub fn which(name: &str, env: &Env) -> Option<PathBuf> {
    if name.contains('/') {
        return crate::paths::is_executable(Path::new(name)).then(|| name.into());
    }
    let path = env.get("PATH").map(String::as_str).unwrap_or("/usr/local/bin:/usr/bin:/bin");
    path.split(':')
        .filter(|d| !d.is_empty())
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file() && crate::paths::is_executable(p))
}

/// Wait for `child` at most `timeout`; None (and the child killed) if it ran over. One that we may not kill is left
/// running: a wait for it might not end.
pub fn wait_for(child: &mut Child, timeout: Duration) -> Option<ExitStatus> {
    let end = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return Some(st),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                if child.kill().is_ok() {
                    let _ = child.wait();
                }
                return None;
            }
        }
    }
}

/// Exit code as Python's returncode: the code, or -signal.
pub fn returncode(st: &ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    st.code().unwrap_or_else(|| -st.signal().unwrap_or(0))
}

/// Run `argv` with output captured; extra environment in `envs`. None if it can't start or runs past `timeout`.
pub fn run(argv: &[&str], envs: &[(&str, &str)], timeout: Duration) -> Option<Output> {
    let mut child = Command::new(argv.first()?)
        .args(&argv[1..])
        .envs(envs.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let reader = |mut r: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = r.read_to_end(&mut b);
            String::from_utf8_lossy(&b).into_owned()
        })
    };
    let out = reader(Box::new(child.stdout.take()?));
    let err = reader(Box::new(child.stderr.take()?));
    let status = wait_for(&mut child, timeout);
    let (stdout, stderr) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    Some(Output { status: status?, stdout, stderr })
}

/// Have the program that `cmd` starts end with rokast, also when rokast is killed outright and can end nothing itself.
/// Linux ends it with the thread that starts it, not with the process: start it from a thread that stays, as main does.
pub fn end_with_us(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    let us = std::process::id() as libc::pid_t;
    let ask = move || {
        // SAFETY: only prctl (procctl) and getppid, between fork and exec (async-signal-safe).
        // If that fails, the program runs as before, not tied to rokast.
        let parent = unsafe {
            #[cfg(target_os = "freebsd")]
            {
                let mut sig: libc::c_int = libc::SIGKILL;
                libc::procctl(libc::P_PID, 0, libc::PROC_PDEATHSIG_CTL, &mut sig as *mut _ as *mut libc::c_void);
            }
            #[cfg(not(target_os = "freebsd"))]
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong);
            libc::getppid()
        };
        // rokast ended before the signal was asked for: nothing would end this one
        if parent == us {
            Ok(())
        } else {
            Err(std::io::Error::from_raw_os_error(libc::ESRCH))
        }
    };
    // SAFETY: `ask` does nothing that is not allowed between fork and exec (see there).
    unsafe { cmd.pre_exec(ask) };
}

/// SIGTERM `child`, then SIGKILL if it is still there after `grace` (ffmpeg at the end of a session). One that we may not
/// signal is left alone, without a wait.
pub fn terminate(child: &mut Child, grace: Duration) {
    if !matches!(child.try_wait(), Ok(None)) {
        return;
    }
    // SAFETY: signalling our own child, not yet reaped, by its pid.
    if unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) } != 0 {
        return;
    }
    wait_for(child, grace);
}

/// The pids of this user's processes whose program (the file name of argv[0]) is `name`.
pub fn pids_named(name: &str) -> Vec<libc::pid_t> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: getuid cannot fail and touches no memory.
    let me = unsafe { libc::getuid() };
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.flatten()
        .filter(|e| e.metadata().is_ok_and(|m| m.uid() == me))
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .filter(|pid: &libc::pid_t| {
            let line = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            let prog = line.split(|b| *b == 0).next().unwrap_or_default();
            prog.rsplit(|b| *b == b'/').next() == Some(name.as_bytes())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_run_and_timeout() {
        let o = run(&["sh", "-c", "echo out; echo err >&2; exit 3"], &[("X", "1")], Duration::from_secs(5)).unwrap();
        assert_eq!((o.stdout.as_str(), o.stderr.as_str(), returncode(&o.status)), ("out\n", "err\n", 3));
        let env = run(&["sh", "-c", "echo $ROKAST_T"], &[("ROKAST_T", "v")], Duration::from_secs(5)).unwrap();
        assert_eq!(env.stdout, "v\n");
        assert!(run(&["sleep", "5"], &[], Duration::from_millis(100)).is_none());
        assert!(run(&["/nonexistent/x"], &[], Duration::from_secs(1)).is_none());
    }

    #[test]
    fn terminate_ends_a_child_that_ignores_sigterm() {
        let mut c = Command::new("sh").args(["-c", "trap '' TERM; sleep 5"]).spawn().unwrap();
        let t0 = Instant::now();
        terminate(&mut c, Duration::from_millis(200));
        assert!(c.try_wait().unwrap().is_some() && t0.elapsed() < Duration::from_secs(2));
        let mut c = Command::new("sleep").arg("5").spawn().unwrap();
        terminate(&mut c, Duration::from_secs(5));
        assert_eq!(c.try_wait().unwrap().and_then(|s| std::os::unix::process::ExitStatusExt::signal(&s)), Some(15));
    }

    #[test]
    fn a_program_ends_with_the_one_that_started_it() {
        use std::io::BufRead;
        const AGAIN: &str = "ROKAST_TEST_STARTS_SLEEP";
        if std::env::var_os(AGAIN).is_some() {
            let mut sleep = Command::new("sleep");
            sleep.arg("30").stdout(Stdio::null()).stderr(Stdio::null());
            end_with_us(&mut sleep);
            println!("\npid {}", sleep.spawn().unwrap().id());
            std::thread::sleep(Duration::from_secs(30));
            return;
        }
        // this test once more, as a program that can be killed
        let mut parent = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "proc::tests::a_program_ends_with_the_one_that_started_it", "--nocapture"])
            .env(AGAIN, "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let said = std::io::BufReader::new(parent.stdout.take().unwrap()).lines();
        let pid = said.map_while(Result::ok).find_map(|l| l.strip_prefix("pid ")?.parse::<libc::pid_t>().ok()).unwrap();
        // SAFETY: signal 0 only asks whether the process is there; SIGKILL goes to the sleep started above.
        let there = || unsafe { libc::kill(pid, 0) == 0 };
        assert!(there());
        parent.kill().unwrap(); // SIGKILL
        parent.wait().unwrap();
        let t0 = Instant::now();
        while there() && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let left = there();
        if left {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert!(!left, "sleep was left running");
    }

    #[test]
    fn test_which() {
        let env: Env = [("PATH".to_string(), "/nonexistent:/bin:/usr/bin".to_string())].into();
        assert!(which("sh", &env).is_some());
        assert_eq!(which("no-such-program-rokast", &env), None);
    }
}
