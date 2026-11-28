//! Positional file I/O: `pread`/`pwrite` on Unix, `ReadFile`/`WriteFile`
//! with an offset on Windows.
//!
//! On Windows the positional calls also move the file cursor; Unix leaves it
//! alone. Callers that use these functions must not also rely on the cursor
//! (`Read`/`Write`/`Seek`) of the same handle.

use std::fs::File;
use std::io;

#[cfg(unix)]
use std::os::unix::fs::FileExt;
#[cfg(windows)]
use std::os::windows::fs::FileExt;

/// The functions of this module as `File` methods, named like Unix's
/// `FileExt`.
pub trait PositionalExt {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize>;
    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<usize>;
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()>;
    fn write_all_at(&self, buf: &[u8], offset: u64) -> io::Result<()>;
}

impl PositionalExt for File {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        read_at(self, buf, offset)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<usize> {
        write_at(self, buf, offset)
    }

    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        read_exact_at(self, buf, offset)
    }

    fn write_all_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        write_all_at(self, buf, offset)
    }
}

/// Reads up to `buf.len()` bytes at `offset`; `Ok(0)` at end of file.
pub fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    #[cfg(unix)]
    {
        FileExt::read_at(file, buf, offset)
    }
    #[cfg(windows)]
    {
        match file.seek_read(buf, offset) {
            // ReadFile reports reading at or past the end as ERROR_HANDLE_EOF.
            Err(error) if error.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_HANDLE_EOF as i32) => Ok(0),
            other => other,
        }
    }
}

/// Writes up to `buf.len()` bytes at `offset`.
pub fn write_at(file: &File, buf: &[u8], offset: u64) -> io::Result<usize> {
    #[cfg(unix)]
    {
        FileExt::write_at(file, buf, offset)
    }
    #[cfg(windows)]
    {
        file.seek_write(buf, offset)
    }
}

/// Fills `buf` from `offset`; `UnexpectedEof` if the file ends first.
pub fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        match read_at(file, buf, offset) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "failed to fill whole buffer")),
            Ok(n) => {
                buf = &mut buf[n..];
                offset += n as u64;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Writes all of `buf` at `offset`.
pub fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        match write_at(file, buf, offset) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "failed to write whole buffer")),
            Ok(n) => {
                buf = &buf[n..];
                offset += n as u64;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positional_writes_and_reads_land_at_their_offsets() {
        let file = tempfile::tempfile().unwrap();
        write_all_at(&file, b"world", 6).unwrap();
        write_all_at(&file, b"hello ", 0).unwrap();
        let mut buf = [0u8; 11];
        read_exact_at(&file, &mut buf, 0).unwrap();
        assert_eq!(&buf, b"hello world");
        let mut tail = [0u8; 3];
        read_exact_at(&file, &mut tail, 8).unwrap();
        assert_eq!(&tail, b"rld");
        // Overwrite in the middle without touching either end.
        write_all_at(&file, b"W", 6).unwrap();
        read_exact_at(&file, &mut buf, 0).unwrap();
        assert_eq!(&buf, b"hello World");
    }

    #[test]
    fn reads_stop_at_the_end_of_the_file() {
        let file = tempfile::tempfile().unwrap();
        write_all_at(&file, b"abc", 0).unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(read_at(&file, &mut buf, 1).unwrap(), 2);
        assert_eq!(&buf[..2], b"bc");
        assert_eq!(read_at(&file, &mut buf, 3).unwrap(), 0, "at the end");
        assert_eq!(read_at(&file, &mut buf, 100).unwrap(), 0, "past the end");
        let error = read_exact_at(&file, &mut buf, 0).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn writing_past_the_end_extends_the_file_with_zeros() {
        let file = tempfile::tempfile().unwrap();
        write_all_at(&file, b"z", 4).unwrap();
        assert_eq!(file.metadata().unwrap().len(), 5);
        let mut buf = [1u8; 5];
        read_exact_at(&file, &mut buf, 0).unwrap();
        assert_eq!(&buf, b"\0\0\0\0z");
    }
}
