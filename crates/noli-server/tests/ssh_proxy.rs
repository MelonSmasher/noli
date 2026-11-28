//! Real CLI process tests against disposable private control sockets.
#![allow(clippy::unwrap_used, clippy::expect_used)]
// Unix only: the SSH proxy is unavailable on Windows (noli#303/#304).
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn proxy(socket: &std::path::Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_noli-server"))
        .args(["ssh-proxy", "--control"])
        .arg(socket)
        .args(["--instance", &"a".repeat(64)])
        .env_remove("HOME")
        .env_remove("NOLI_SERVER_DIR")
        .env_remove("NOLI_DATA_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn wait_bounded(child: &mut Child) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("SSH proxy failed to exit after peer EOF");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn cli_forwards_all_bytes_half_closes_stdin_and_drains_final_output() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("mesh.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let input: Vec<u8> = (0..300_000).map(|n| (n % 251) as u8).collect();
    let expected = input.clone();
    let worker = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut request = String::new();
        reader.read_line(&mut request).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&request).unwrap(),
            serde_json::json!({"op":"ssh_dial","instance_id":"a".repeat(64)})
        );
        reader
            .get_mut()
            .write_all(b"{\"ok\":true,\"value\":null}\nSSH-2.0-fixture\r\n\0\xff")
            .unwrap();
        // macOS SO_RCVTIMEO can report WouldBlock after SHUT_WR even
        // though the next read immediately observes EOF. Use readiness and
        // one absolute deadline rather than timed blocking reads here.
        reader.get_mut().set_read_timeout(None).unwrap();
        reader.get_mut().set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut bytes = Vec::new();
        let mut buffer = [0_u8; 65536];
        loop {
            assert!(
                Instant::now() < deadline,
                "SSH proxy did not half-close stdin"
            );
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(size) => bytes.extend_from_slice(&buffer[..size]),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    let mut descriptors = [filedescriptor::pollfd {
                        fd: reader.get_ref().as_raw_fd(),
                        events: filedescriptor::POLLIN,
                        revents: 0,
                    }];
                    match filedescriptor::poll(
                        &mut descriptors,
                        Some(deadline.saturating_duration_since(Instant::now())),
                    ) {
                        Ok(_) => {}
                        Err(filedescriptor::Error::Poll(error))
                            if error.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(error) => panic!("fixture poll failed: {error}"),
                    }
                }
                Err(error) => panic!("fixture read failed: {error}"),
            }
        }
        reader.get_mut().set_nonblocking(false).unwrap();
        assert_eq!(bytes, expected);
        reader.get_mut().write_all(&bytes).unwrap();
        reader.get_mut().write_all(b"after stdin EOF").unwrap();
        reader.get_mut().shutdown(Shutdown::Write).unwrap();
    });
    let mut child = proxy(&socket);
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(&input).unwrap());
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap();
    worker.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut expected = b"SSH-2.0-fixture\r\n\0\xff".to_vec();
    expected.extend((0..300_000).map(|n| (n % 251) as u8));
    expected.extend_from_slice(b"after stdin EOF");
    assert_eq!(output.stdout, expected);
    assert!(output.stderr.is_empty());
}

#[test]
fn peer_eof_exits_even_when_stdin_remains_open() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("mesh.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let worker = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let mut request = String::new();
        reader.read_line(&mut request).unwrap();
        reader
            .get_mut()
            .write_all(b"{\"ok\":true,\"value\":null}\nfinal bytes")
            .unwrap();
    });
    let mut child = proxy(&socket);
    let _stdin = child.stdin.take().unwrap();
    let status = wait_bounded(&mut child);
    let mut output = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut output)
        .unwrap();
    worker.join().unwrap();
    assert!(status.success());
    assert_eq!(output, b"final bytes");
}

#[test]
fn rejected_unavailable_and_invalid_setup_write_only_stderr() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("mesh.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let worker = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let mut request = String::new();
        reader.read_line(&mut request).unwrap();
        reader
            .get_mut()
            .write_all(b"{\"ok\":false,\"error\":\"server not paired\"}\n")
            .unwrap();
    });
    let output = proxy(&socket).wait_with_output().unwrap();
    worker.join().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("server not paired"));
    let output = proxy(&directory.path().join("absent.sock"))
        .wait_with_output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let output = Command::new(env!("CARGO_BIN_EXE_noli-server"))
        .args([
            "ssh-proxy",
            "--control",
            "relative",
            "--instance",
            "injection\n",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
}

#[test]
fn proxy_restores_shared_stdio_descriptor_flags() {
    use nix::fcntl::{FcntlArg, fcntl};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("mesh.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let worker = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let mut request = String::new();
        reader.read_line(&mut request).unwrap();
        reader
            .get_mut()
            .write_all(b"{\"ok\":true,\"value\":null}\n")
            .unwrap();
    });
    let (input, _input_peer) = UnixStream::pair().unwrap();
    let (output, _output_peer) = UnixStream::pair().unwrap();
    let input_flags = fcntl(&input, FcntlArg::F_GETFL).unwrap();
    let output_flags = fcntl(&output, FcntlArg::F_GETFL).unwrap();
    let stdin: OwnedFd = input.try_clone().unwrap().into();
    let stdout: OwnedFd = output.try_clone().unwrap().into();
    let mut child = Command::new(env!("CARGO_BIN_EXE_noli-server"))
        .args(["ssh-proxy", "--control"])
        .arg(&socket)
        .args(["--instance", &"a".repeat(64)])
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    assert!(wait_bounded(&mut child).success());
    worker.join().unwrap();
    assert_eq!(fcntl(&input, FcntlArg::F_GETFL).unwrap(), input_flags);
    assert_eq!(fcntl(&output, FcntlArg::F_GETFL).unwrap(), output_flags);
}
