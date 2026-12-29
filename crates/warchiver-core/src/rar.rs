//! Only libarchive's RAR readers are enabled. Disk writes belong to the visitor.
use crate::backends::{Visit, WalkCfg};
use crate::io_util::{CountingReader, ReadSeek};
use crate::{Entry, EntryKind, Error, Result};
use std::ffi::{c_char, c_int, c_void, CStr};
use std::io::{self, Read};
use std::ptr;

type Handle = *mut c_void;
type ReadCallback = unsafe extern "C" fn(Handle, Handle, *mut *const c_void) -> isize;

#[link(name = "archive")]
unsafe extern "C" {
    fn archive_read_new() -> Handle;
    fn archive_read_support_format_rar(a: Handle) -> c_int;
    fn archive_read_support_format_rar5(a: Handle) -> c_int;
    fn archive_read_open(
        a: Handle,
        data: Handle,
        open: Option<unsafe extern "C" fn(Handle, Handle) -> c_int>,
        read: ReadCallback,
        close: Option<unsafe extern "C" fn(Handle, Handle) -> c_int>,
    ) -> c_int;
    fn archive_read_next_header(a: Handle, entry: *mut Handle) -> c_int;
    fn archive_read_data(a: Handle, dst: Handle, n: usize) -> isize;
    fn archive_read_free(a: Handle) -> c_int;
    fn archive_error_string(a: Handle) -> *const c_char;
    fn archive_entry_pathname_utf8(e: Handle) -> *const c_char;
    fn archive_entry_filetype(e: Handle) -> u32;
    fn archive_entry_size(e: Handle) -> i64;
    fn archive_entry_size_is_set(e: Handle) -> c_int;
    fn archive_entry_is_encrypted(e: Handle) -> c_int;
    fn archive_entry_hardlink(e: Handle) -> *const c_char;
}

struct Input {
    reader: CountingReader<Box<dyn ReadSeek>>,
    buf: Box<[u8]>,
}

// SAFETY: archive_read_open receives a live, exclusive Input until archive_read_free.
// The buffer remains valid until libarchive asks for the next block.
unsafe extern "C" fn refill(_: Handle, data: Handle, out: *mut *const c_void) -> isize {
    std::panic::catch_unwind(|| {
        let input = unsafe { &mut *data.cast::<Input>() };
        unsafe { *out = input.buf.as_ptr().cast() };
        match input.reader.read(&mut input.buf) {
            Ok(n) if n <= input.buf.len() => n as isize,
            _ => -1,
        }
    })
    .unwrap_or(-1)
}

struct Decoder(Handle);

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: sole owner of the initialized handle.
        unsafe {
            archive_read_free(self.0);
        }
    }
}

impl Decoder {
    fn message(&self) -> String {
        // SAFETY: copy the diagnostic before calling libarchive again.
        unsafe {
            let p = archive_error_string(self.0);
            if p.is_null() {
                "RAR decoding failed".into()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        }
    }
}

impl Read for Decoder {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // SAFETY: the output slice is writable for the supplied length.
        let n = unsafe { archive_read_data(self.0, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, self.message()));
        }
        Ok(n as usize)
    }
}

pub(super) fn walk(reader: Box<dyn ReadSeek>, cfg: &WalkCfg, visit: Visit) -> Result<()> {
    let mut input = Input {
        reader: CountingReader::new(reader, cfg.input_counter.clone()),
        buf: vec![0; 65536].into_boxed_slice(),
    };
    // SAFETY: decoder drops before input. Header and pathname are borrowed only
    // until the next archive call and never passed to the visitor as pointers.
    unsafe {
        let a = archive_read_new();
        if a.is_null() {
            return Err(Error::Unsupported(
                "libarchive initialization failed".into(),
            ));
        }
        let mut decoder = Decoder(a);
        if archive_read_support_format_rar(a) != 0 || archive_read_support_format_rar5(a) != 0 {
            return Err(Error::Unsupported(decoder.message()));
        }
        if archive_read_open(a, ptr::addr_of_mut!(input).cast(), None, refill, None) != 0 {
            return Err(Error::Corrupt(decoder.message()));
        }
        loop {
            let mut e = ptr::null_mut();
            match archive_read_next_header(a, &mut e) {
                1 => return Ok(()), // ARCHIVE_EOF
                0 if !e.is_null() => (),
                _ => return Err(Error::Corrupt(decoder.message())),
            }
            if archive_entry_is_encrypted(e) != 0 {
                return Err(Error::Unsupported("encrypted RAR archives".into()));
            }
            let name = archive_entry_pathname_utf8(e);
            if name.is_null() {
                return Err(Error::Corrupt("invalid RAR pathname".into()));
            }
            let path = CStr::from_ptr(name)
                .to_str()
                .map_err(|_| Error::Corrupt("invalid RAR pathname".into()))?
                .to_owned();
            let kind = if !archive_entry_hardlink(e).is_null() {
                EntryKind::Hardlink
            } else {
                match archive_entry_filetype(e) {
                    0o100000 => EntryKind::File,
                    0o040000 => EntryKind::Dir,
                    _ => EntryKind::Other,
                }
            };
            let mut entry = Entry::new(path, kind);
            if archive_entry_size_is_set(e) != 0 {
                entry.size = u64::try_from(archive_entry_size(e)).ok();
            }
            if cfg.need_data {
                visit(&entry, &mut decoder)?;
            } else {
                visit(&entry, &mut io::empty())?;
            }
        }
    }
}

// libarchive can return EOF without checking stored members' CRCs. Only run
// the external tester after the visitor has applied the normal resource limits.
pub(super) fn check_crc(path: &std::path::Path, cancel: &crate::CancelToken) -> Result<()> {
    use std::process::{Command, Stdio};
    use std::time::Duration;
    cancel.check()?;
    let path = std::fs::canonicalize(path).map_err(|e| Error::io("RAR path", e))?;
    if path
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .any(|b| matches!(b, b'*' | b'?'))
    {
        return Err(Error::Unsupported(
            "unrar treats * and ? as wildcards. Rename the archive before testing.".into(),
        ));
    }
    let mut child = Command::new("unrar")
        .args(["t", "-cfg-", "-p-", "-idq", "--"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                Error::Unsupported("install unrar to verify RAR checksums".into())
            } else {
                Error::io("start unrar", e)
            }
        })?;
    loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Cancelled);
        }
        match child.try_wait() {
            Ok(None) => std::thread::sleep(Duration::from_millis(30)),
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(Error::Corrupt(format!(
                    "RAR integrity check failed ({status})"
                )))
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::io("wait for unrar", e));
            }
        }
    }
}
