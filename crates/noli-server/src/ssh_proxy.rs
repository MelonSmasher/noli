//! Raw SSH compatibility transport. Only the local authenticated mesh helper
//! can open a connection; this module has no peer-address or fallback path.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::path::PathBuf;

use filedescriptor::{FileDescriptor, POLLIN, POLLOUT, poll, pollfd};
use nix::fcntl::{FcntlArg, OFlag, fcntl};

struct StdioFlags {
    descriptor: FileDescriptor,
    original: OFlag,
}

impl StdioFlags {
    fn nonblocking(descriptor: &FileDescriptor) -> io::Result<Self> {
        let descriptor = FileDescriptor::dup(descriptor).map_err(io::Error::other)?;
        let original = OFlag::from_bits_retain(fcntl(&descriptor, FcntlArg::F_GETFL)?);
        fcntl(&descriptor, FcntlArg::F_SETFL(original | OFlag::O_NONBLOCK))?;
        Ok(Self {
            descriptor,
            original,
        })
    }
}

impl Drop for StdioFlags {
    fn drop(&mut self) {
        let _ = fcntl(&self.descriptor, FcntlArg::F_SETFL(self.original));
    }
}

pub fn run(control: PathBuf, instance: String) -> Result<(), String> {
    if !control.is_absolute()
        || instance.len() != 64
        || !instance
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(
            "SSH proxy requires an absolute control socket and canonical instance ID.".into(),
        );
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let stream = runtime
        .block_on(noli_mesh::MeshClient::new(control).dial_ssh(&instance))
        .map_err(|e| e.to_string())?
        .into_std()
        .map_err(|e| e.to_string())?;
    let input = FileDescriptor::dup(&io::stdin()).map_err(|e| e.to_string())?;
    let output = FileDescriptor::dup(&io::stdout()).map_err(|e| e.to_string())?;
    relay(stream, input, output).map_err(|e| format!("SSH proxy I/O failed: {e}"))
}

struct Pending {
    bytes: [u8; 65536],
    start: usize,
    end: usize,
}

impl Pending {
    fn new() -> Self {
        Self {
            bytes: [0; 65536],
            start: 0,
            end: 0,
        }
    }

    fn empty(&self) -> bool {
        self.start == self.end
    }

    fn receive(&mut self, source: &mut impl Read) -> io::Result<bool> {
        match source.read(&mut self.bytes) {
            Ok(0) => Ok(false),
            Ok(size) => {
                self.start = 0;
                self.end = size;
                Ok(true)
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(true)
            }
            Err(e) => Err(e),
        }
    }

    fn send(&mut self, target: &mut impl Write) -> io::Result<()> {
        match target.write(&self.bytes[self.start..self.end]) {
            Ok(0) => Err(io::ErrorKind::WriteZero.into()),
            Ok(size) => {
                self.start += size;
                Ok(())
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
}

// Poll instead of Tokio stdin's blocking worker: when the peer exits while
// stdin is still open the process must exit, not wait forever for that worker.
fn relay(
    mut stream: std::os::unix::net::UnixStream,
    mut input: FileDescriptor,
    mut output: FileDescriptor,
) -> io::Result<()> {
    let _input_flags = StdioFlags::nonblocking(&input)?;
    let _output_flags = StdioFlags::nonblocking(&output)?;
    stream.set_nonblocking(true)?;
    let mut outgoing = Pending::new();
    let mut incoming = Pending::new();
    let mut input_open = true;
    let mut peer_open = true;
    let mut write_open = true;
    loop {
        if !peer_open && incoming.empty() {
            return Ok(());
        }
        if !input_open && outgoing.empty() && write_open {
            stream.shutdown(Shutdown::Write)?;
            write_open = false;
        }
        let stream_events = (if peer_open && incoming.empty() {
            POLLIN
        } else {
            0
        }) | (if !outgoing.empty() { POLLOUT } else { 0 });
        let mut descriptors = [
            pollfd {
                fd: if input_open && outgoing.empty() {
                    input.as_raw_fd()
                } else {
                    -1
                },
                events: POLLIN,
                revents: 0,
            },
            pollfd {
                fd: if stream_events != 0 {
                    stream.as_raw_fd()
                } else {
                    -1
                },
                events: stream_events,
                revents: 0,
            },
            pollfd {
                fd: if !incoming.empty() {
                    output.as_raw_fd()
                } else {
                    -1
                },
                events: POLLOUT,
                revents: 0,
            },
        ];
        // filedescriptor uses select on macOS and rejects the negative-fd
        // convention supported by poll elsewhere. Pack only interested fds.
        let mut active = descriptors;
        let mut indices = [0_usize; 3];
        let mut count = 0;
        for (index, descriptor) in descriptors.iter().enumerate() {
            if descriptor.fd >= 0 {
                active[count] = *descriptor;
                indices[count] = index;
                count += 1;
            }
        }
        match poll(&mut active[..count], None) {
            Ok(_) => {}
            Err(filedescriptor::Error::Poll(e)) if e.kind() == io::ErrorKind::Interrupted => {
                continue;
            }
            Err(e) => return Err(io::Error::other(e)),
        }
        for index in 0..count {
            descriptors[indices[index]].revents = active[index].revents;
        }
        if descriptors
            .iter()
            .any(|descriptor| descriptor.revents & nix::libc::POLLNVAL != 0)
        {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "Invalid SSH proxy descriptor.",
            ));
        }
        if descriptors[0].revents != 0 {
            input_open = outgoing.receive(&mut input)?;
        }
        // Read first so a peer's final EOF wins over its closed write half.
        if descriptors[1].revents != 0 && peer_open && incoming.empty() {
            peer_open = incoming.receive(&mut stream)?;
        }
        if descriptors[1].revents != 0 && peer_open && !outgoing.empty() {
            outgoing.send(&mut stream)?;
        }
        if descriptors[2].revents != 0 && !incoming.empty() {
            incoming.send(&mut output)?;
        }
    }
}
