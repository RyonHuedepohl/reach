//! Two OS processes, two identity directories, one encrypted session.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn mingw_bin() -> Option<PathBuf> {
    let candidate = PathBuf::from(r"C:\Users\Ryon\AppData\Local\Microsoft\WinGet\Packages\BrechtSanders.WinLibs.POSIX.UCRT_Microsoft.Winget.Source_8wekyb3d8bbwe\mingw64\bin");
    if candidate.join("gcc.exe").exists() {
        Some(candidate)
    } else {
        None
    }
}

fn reach(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_reach"));
    command.arg("--data-dir").arg(dir).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(bin) = mingw_bin() {
        let path = std::env::var("PATH").unwrap_or_default();
        command.env("PATH", format!("{};{path}", bin.display()));
    }
    command
}

fn wait_for_port(path: &Path) -> u16 {
    let start = Instant::now();
    loop {
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(port) = text.trim().parse::<u16>() {
                return port;
            }
        }
        if start.elapsed() > Duration::from_secs(20) {
            panic!("host did not write a port file");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn finish(child: &mut std::process::Child, label: &str) -> (i32, String) {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            let mut stderr = String::new();
            if let Some(pipe) = child.stderr.as_mut() {
                use std::io::Read;
                let _ = pipe.read_to_string(&mut stderr);
            }
            return (status.code().unwrap_or(1), stderr);
        }
        if start.elapsed() > Duration::from_secs(30) {
            let _ = child.kill();
            let _ = child.wait();
            let mut stderr = String::new();
            if let Some(pipe) = child.stderr.as_mut() {
                use std::io::Read;
                let _ = pipe.read_to_string(&mut stderr);
            }
            panic!("{label} did not exit: {stderr}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn run_pair(decision: &str, expect: &str) {
    let root = std::env::temp_dir().join(format!("reach-pair-{}", uuid_ish()));
    let host_dir = root.join("host");
    let viewer_dir = root.join("viewer");
    std::fs::create_dir_all(&host_dir).unwrap();
    std::fs::create_dir_all(&viewer_dir).unwrap();
    let port_file = root.join("port");
    let mut host = reach(&host_dir)
        .arg("--script")
        .arg("host")
        .arg("--decision")
        .arg(decision)
        .arg("--port-file")
        .arg(&port_file)
        .spawn()
        .unwrap();
    let port = wait_for_port(&port_file);
    let mut viewer = reach(&viewer_dir)
        .arg("--script")
        .arg("viewer")
        .arg("--expect")
        .arg(expect)
        .arg("--connect")
        .arg(format!("127.0.0.1:{port}"))
        .spawn()
        .unwrap();
    let (viewer_code, viewer_err) = finish(&mut viewer, "viewer");
    let (host_code, host_err) = finish(&mut host, "host");
    assert_eq!(viewer_code, 0, "viewer failed: {viewer_err}");
    assert_eq!(host_code, 0, "host failed: {host_err}");
    let host_result = std::fs::read_to_string(host_dir.join("host-result.txt")).unwrap();
    let viewer_result = std::fs::read_to_string(viewer_dir.join("viewer-result.txt")).unwrap();
    if decision == "deny" {
        assert!(host_result.contains("opened=false"), "{host_result}");
        assert!(viewer_result.contains("frames=0"), "{viewer_result}");
        assert!(viewer_result.contains("rejected=denied"), "{viewer_result}");
    } else {
        assert!(host_result.contains("opened=true"), "{host_result}");
        assert!(host_result.contains("closed=true"), "{host_result}");
        assert!(host_result.contains("pointers=1") || host_result.lines().any(|line| line.starts_with("pointers=") && !line.ends_with("=0")), "{host_result}");
        assert!(host_result.lines().any(|line| line.starts_with("keys=") && !line.ends_with("=0")), "{host_result}");
        assert!(viewer_result.lines().any(|line| line.starts_with("frames=") && !line.ends_with("=0")), "{viewer_result}");
    }
    let _ = std::fs::remove_dir_all(root);
}

fn uuid_ish() -> String {
    format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())
}

#[test]
fn denied_peer_gets_no_frames() {
    run_pair("deny", "deny");
}

#[test]
fn allowed_peer_gets_video_input_and_stop() {
    run_pair("allow", "frames");
}
