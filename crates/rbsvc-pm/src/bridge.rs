//! `android.os.FileBridge`: how `PackageInstaller.Session.openWrite` hands a stage file to an app.
//!
//! With the framework's default (`fw.revocable_fd` = false) the app does NOT get the file descriptor of the file: it gets one end of a
//! socket and wraps it in `FileBridge.FileBridgeOutputStream`, which talks a tiny protocol (FileBridge.java, A16):
//!
//! ```text
//! client -> server   8 bytes, big endian: cmd, len                (CMD_WRITE = 1, CMD_FSYNC = 2, CMD_CLOSE = 3)
//!                    CMD_WRITE is followed by `len` bytes of data; the other commands carry no data
//! server -> client   FSYNC and CLOSE are acknowledged by echoing the 8 byte header; CLOSE ends the bridge
//! ```
//!
//! [`serve`] is the server (a thread per `openWrite`, like system_server's `FileBridge`), [`BridgeWriter`] the client used by our own
//! tools (`rbpm-install`, the tests).

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;

pub const CMD_WRITE: u32 = 1;
pub const CMD_FSYNC: u32 = 2;
pub const CMD_CLOSE: u32 = 3;
const MSG_LENGTH: usize = 8;

/// Start the server for `target`; the returned descriptor is the client end (the `ParcelFileDescriptor` of `openWrite`).
pub fn serve(target: File) -> io::Result<OwnedFd> {
    let (server, client) = UnixStream::pair()?;
    std::thread::Builder::new().name("filebridge".into()).spawn(move || {
        let _ = run(server, target);
    })?;
    Ok(OwnedFd::from(client))
}

/// The bridge loop; returns when the client closes, says CLOSE or the protocol breaks.
pub fn run(mut server: UnixStream, mut target: File) -> io::Result<()> {
    let mut hdr = [0u8; MSG_LENGTH];
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match server.read_exact(&mut hdr) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e),
        }
        let cmd = u32::from_be_bytes(hdr[0..4].try_into().unwrap());
        match cmd {
            CMD_WRITE => {
                let mut len = u32::from_be_bytes(hdr[4..8].try_into().unwrap()) as usize;
                while len > 0 {
                    let n = len.min(buf.len());
                    server.read_exact(&mut buf[..n]).map_err(|e| io::Error::new(e.kind(), format!("Unexpected EOF; still expected {len} bytes")))?;
                    target.write_all(&buf[..n])?;
                    len -= n;
                }
            }
            CMD_FSYNC => {
                target.sync_all()?;
                server.write_all(&hdr)?;
            }
            CMD_CLOSE => {
                target.sync_all()?;
                drop(target);
                server.write_all(&hdr)?;
                return Ok(());
            }
            other => return Err(io::Error::new(io::ErrorKind::InvalidData, format!("bad bridge command {other}"))),
        }
    }
}

/// `FileBridge.FileBridgeOutputStream`.
pub struct BridgeWriter {
    s: UnixStream,
}

impl BridgeWriter {
    pub fn new(fd: OwnedFd) -> BridgeWriter {
        BridgeWriter { s: UnixStream::from(fd) }
    }

    fn command(&mut self, cmd: u32) -> io::Result<()> {
        let mut h = [0u8; MSG_LENGTH];
        h[0..4].copy_from_slice(&cmd.to_be_bytes());
        self.s.write_all(&h)?;
        let mut ack = [0u8; MSG_LENGTH];
        self.s.read_exact(&mut ack).map_err(|_| io::Error::other("Failed to execute command across bridge"))?;
        if ack[0..4] == h[0..4] {
            Ok(())
        } else {
            Err(io::Error::other("Failed to execute command across bridge"))
        }
    }

    pub fn fsync(&mut self) -> io::Result<()> {
        self.command(CMD_FSYNC)
    }

    /// `close()`: the server fsyncs, closes the file and acknowledges.
    pub fn close(mut self) -> io::Result<()> {
        self.command(CMD_CLOSE)
    }
}

impl Write for BridgeWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut h = [0u8; MSG_LENGTH];
        h[0..4].copy_from_slice(&CMD_WRITE.to_be_bytes());
        h[4..8].copy_from_slice(&(data.len() as u32).to_be_bytes());
        self.s.write_all(&h)?;
        self.s.write_all(data)?;
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Seek;

    fn temp_file(tag: &str) -> (File, std::path::PathBuf) {
        let p = std::env::temp_dir().join(format!("rbbridge-{tag}-{}", std::process::id()));
        (File::options().read(true).write(true).create(true).truncate(true).open(&p).unwrap(), p)
    }

    #[test]
    fn writes_fsync_and_close_are_framed_and_acknowledged() {
        let (f, p) = temp_file("a");
        let fd = serve(f.try_clone().unwrap()).unwrap();
        let mut w = BridgeWriter::new(fd);
        w.write_all(b"hello ").unwrap();
        w.write_all(&vec![7u8; 200_000]).unwrap();
        w.fsync().unwrap();
        w.close().unwrap();
        let mut f = f;
        f.rewind().unwrap();
        let mut got = Vec::new();
        f.read_to_end(&mut got).unwrap();
        assert_eq!(&got[..6], b"hello ");
        assert_eq!(got.len(), 6 + 200_000);
        assert!(got[6..].iter().all(|b| *b == 7));
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn the_wire_bytes_are_what_filebridge_java_sends() {
        // CMD_WRITE, len 3, data; then FSYNC: the ack is the 8 byte header echoed (client reads 8 bytes and compares the command)
        let (f, p) = temp_file("b");
        let fd = serve(f).unwrap();
        let mut s = UnixStream::from(fd);
        s.write_all(&[0, 0, 0, 1, 0, 0, 0, 3, b'a', b'b', b'c', 0, 0, 0, 2, 0, 0, 0, 0]).unwrap();
        let mut ack = [0u8; 8];
        s.read_exact(&mut ack).unwrap();
        assert_eq!(&ack[0..4], &[0, 0, 0, 2]);
        assert_eq!(std::fs::read(&p).unwrap(), b"abc");
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn eof_without_close_ends_the_bridge_quietly() {
        let (a, b) = UnixStream::pair().unwrap();
        let (f, p) = temp_file("c");
        let t = std::thread::spawn(move || run(b, f));
        drop(a);
        assert!(t.join().unwrap().is_ok());
        let _ = std::fs::remove_file(p);
    }
}
