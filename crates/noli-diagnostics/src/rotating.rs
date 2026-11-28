//! Size-bounded files with a single owner of the active file descriptor.
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use parking_lot::Mutex;

#[derive(Clone, Debug)]
pub struct RotatingLog(Arc<Mutex<Writer>>);
#[derive(Debug)]
struct Writer { path: PathBuf, file: File, bytes: u64, limit: u64, files: usize }
impl RotatingLog {
    pub fn open(path: &Path, limit: u64, files: usize) -> io::Result<Self> {
        if limit == 0 || files == 0 { return Err(io::Error::other("Log bounds must be nonzero")); }
        if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
        // Discard legacy oversized files rather than retaining an unbounded archive.
        for n in 0..files {
            let name = archive(path, n);
            match fs::metadata(&name) {
                Ok(meta) if meta.len() > limit => { super::private_file(&name, false)?; }
                Ok(_) => {},
                Err(error) if error.kind() == io::ErrorKind::NotFound => {},
                Err(error) => return Err(error),
            }
        }
        let file = super::private_file(path, true)?;
        let bytes = file.metadata()?.len();
        Ok(Self(Arc::new(Mutex::new(Writer { path: path.into(), file, bytes, limit, files }))))
    }
}
fn archive(path: &Path, n: usize) -> PathBuf {
    if n == 0 { return path.into(); }
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{n}"));
    name.into()
}
impl Writer {
    fn rotate(&mut self) -> io::Result<()> {
        for n in (1..self.files).rev() {
            match fs::rename(archive(&self.path, n - 1), archive(&self.path, n)) {
                Ok(()) => {},
                Err(error) if error.kind() == io::ErrorKind::NotFound => {},
                Err(error) => return Err(error),
            }
        }
        self.file = super::private_file(&self.path, false)?;
        self.bytes = 0;
        Ok(())
    }
}
impl Write for RotatingLog {
    fn write(&mut self, mut bytes: &[u8]) -> io::Result<usize> {
        let len = bytes.len();
        let mut writer = self.0.lock();
        if !bytes.is_empty() && writer.bytes != 0 && bytes.len() as u64 > writer.limit - writer.bytes { writer.rotate()?; }
        while !bytes.is_empty() {
            if writer.bytes == writer.limit { writer.rotate()?; }
            let count = bytes.len().min((writer.limit - writer.bytes) as usize);
            writer.file.write_all(&bytes[..count])?;
            writer.bytes += count as u64;
            bytes = &bytes[count..];
        }
        Ok(len)
    }
    fn flush(&mut self) -> io::Result<()> { self.0.lock().file.flush() }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn rotates_shared_handles_and_bounds_oversized_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.log");
        let mut log = RotatingLog::open(&path, 8, 3).unwrap();
        let mut other = log.clone();
        for value in [b"11111111", b"22222222", b"33333333", b"44444444"] { other.write_all(value).unwrap(); }
        log.write_all(b"55555555").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"55555555");
        assert_eq!(fs::read(archive(&path, 1)).unwrap(), b"44444444");
        assert_eq!(fs::read(archive(&path, 2)).unwrap(), b"33333333");
        assert!(!archive(&path, 3).exists());
        log.write_all(&[b'x'; 100]).unwrap();
        for n in 0..3 { assert!(fs::metadata(archive(&path, n)).unwrap().len() <= 8); }
    }
    #[test]
    fn bounds_legacy_files_and_reopens_at_existing_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.log");
        fs::write(&path, [b'x'; 100]).unwrap();
        fs::write(archive(&path, 1), [b'x'; 100]).unwrap();
        let mut log = RotatingLog::open(&path, 8, 3).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), 0);
        assert_eq!(fs::metadata(archive(&path, 1)).unwrap().len(), 0);
        log.write_all(b"123456").unwrap();
        drop(log);
        RotatingLog::open(&path, 8, 3).unwrap().write_all(b"abcd").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"abcd");
        assert_eq!(fs::read(archive(&path, 1)).unwrap(), b"123456");
    }
}
