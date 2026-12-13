//! Startup-only, process-isolated Vulkan capability discovery. The child
//! never inherits an EGL context and cannot block the compositor indefinitely.
use std::{
    io::{self, Read},
    os::fd::AsRawFd,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub(crate) const COMMAND: &str = "__typhon-yuv-probe";
const RESULT: &str = "TYPHON_YUV_PROBE_RESULT=";
const DEADLINE: Duration = Duration::from_secs(3);
type Pairs = Vec<(u32, u64)>;
type Request = (i64, i64, Vec<u64>);

pub(crate) fn run_child(args: &[String]) -> io::Result<()> {
    let [request] = args else {
        return Err(io::Error::other("invalid YUV probe arguments"));
    };
    let (major, minor, modifiers): Request = serde_json::from_str(request)?;
    if major < 0 || minor < 0 || modifiers.len() > 4096 {
        return Err(io::Error::other("invalid YUV probe request"));
    }
    let pairs =
        oblivion_one::render_backend::vulkan_yuv::experimental_yuv_pairs(major, minor, &modifiers)
            .map_err(|error| io::Error::other(error.to_string()))?;
    println!("{RESULT}{}", serde_json::to_string(&pairs)?);
    Ok(())
}

pub(crate) fn qualify(major: i64, minor: i64, modifiers: Vec<u64>) -> io::Result<Pairs> {
    if modifiers.is_empty() {
        return Ok(Vec::new());
    }
    let request = serde_json::to_string(&(major, minor, modifiers))?;
    // Linux resolves this in the child, retaining the exact executable
    // inode even if a new Typhon build is installed while we are running.
    let mut command = Command::new("/proc/self/exe");
    #[cfg(not(test))]
    command.args([COMMAND, &request]);
    #[cfg(test)]
    command
        .args([
            "--ignored",
            "--exact",
            "yuv_probe::tests::probe_child",
            "--nocapture",
        ])
        .env("TYPHON_INTERNAL_YUV_PROBE_REQUEST", &request);
    let result = run_bounded(&mut command, DEADLINE).and_then(|output| parse_result(&output));
    if let Err(error) = &result {
        eprintln!("typhon bootstrap: experimental Wayland YUV probe unavailable: {error}");
    }
    result
}

fn run_bounded(command: &mut Command, timeout: Duration) -> io::Result<String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    oblivion_one::process::prepare_child_signal_mask(command);
    let mut child = command.spawn()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
            result => {
                // Never block on wait after a driver enters uninterruptible
                // sleep. Reap asynchronously if SIGKILL cannot finish promptly.
                let _ = child.kill();
                if !matches!(child.try_wait(), Ok(Some(_))) {
                    let _ = std::thread::Builder::new()
                        .name("typhon-probe-reaper".into())
                        .spawn(move || {
                            let _ = child.wait();
                        });
                }
                return Err(match result {
                    Err(error) => error,
                    _ => io::Error::new(
                        io::ErrorKind::TimedOut,
                        "Vulkan capability probe deadline exceeded",
                    ),
                });
            }
        }
    };
    if !status.success() {
        return Err(io::Error::other(format!(
            "Vulkan capability probe exited: {status}"
        )));
    }
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("probe stdout unavailable"))?;
    // Avoid blocking if a foreign driver left a descendant holding the pipe.
    let fd = stdout.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut bytes = Vec::new();
    stdout.take(16385).read_to_end(&mut bytes)?;
    if bytes.len() > 16384 {
        return Err(io::Error::other("oversized YUV probe response"));
    }
    String::from_utf8(bytes).map_err(io::Error::other)
}

fn parse_result(output: &str) -> io::Result<Pairs> {
    let mut lines = output.lines().filter_map(|line| line.strip_prefix(RESULT));
    let response = lines
        .next()
        .ok_or_else(|| io::Error::other("missing YUV probe response"))?;
    if lines.next().is_some() {
        return Err(io::Error::other("duplicate YUV probe response"));
    }
    let mut pairs: Pairs = serde_json::from_str(response)?;
    if pairs.len() > 4
        || pairs
            .iter()
            .any(|(f, m)| !oblivion_one::render_backend::vulkan_yuv::experimental_yuv_pair(*f, *m))
    {
        return Err(io::Error::other("unqualified YUV probe response"));
    }
    pairs.sort_unstable();
    pairs.dedup();
    Ok(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "internal child of isolated GPU qualification"]
    fn probe_child() {
        if let Ok(request) = std::env::var("TYPHON_INTERNAL_YUV_PROBE_REQUEST") {
            run_child(&[request]).unwrap();
        }
    }

    #[test]
    fn probe_timeout_is_bounded() {
        let start = Instant::now();
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("30");
        let error = run_bounded(&mut cmd, Duration::from_millis(40)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn probe_protocol_rejects_invalid_or_missing_pairs() {
        assert!(parse_result("noise").is_err());
        assert!(parse_result("TYPHON_YUV_PROBE_RESULT=[[0,0]]").is_err());
        assert!(parse_result("TYPHON_YUV_PROBE_RESULT=[]\nTYPHON_YUV_PROBE_RESULT=[]").is_err());
        assert_eq!(
            parse_result("TYPHON_YUV_PROBE_RESULT=[]").unwrap(),
            Vec::new()
        );
    }
}
