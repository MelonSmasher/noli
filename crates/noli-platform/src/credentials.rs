//! Windows Credential Manager: generic credentials persisted on this machine
//! only (`CRED_PERSIST_LOCAL_MACHINE`), so a secret never roams with the
//! user's profile to other machines.
//!
//! A logon without a credential set (an SSH session with key
//! authentication, a service without a profile) has no vault: every call then
//! fails with [`io::ErrorKind::Unsupported`] and says so, never falling back
//! to another store.
//!
//! # Large secrets
//!
//! One credential holds at most [`PART_BYTES`] (2560) bytes, less than an
//! OAuth token set with an ID token or a service-account key. A larger
//! secret is split into numbered part credentials named
//! `<target>/~noli-part/<generation>/<index>`, and `<target>` itself holds a
//! header: a magic prefix that UTF-8 text can't start with, a random
//! generation, the length and the SHA-256 of the whole secret. A write
//! stores every part of a new generation first and replaces the header last,
//! with one `CredWriteW`, so a reader sees either the old secret or the new
//! one: if the parts it read don't match the header it read (a writer
//! replaced both meanwhile), it reads the header again. Parts of other
//! generations are removed after the header is replaced.
//!
//! Readers need no lock. Writers of one target must be serialized (Noli's
//! server holds its keychain lock across every write).

use std::io;

use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// The largest secret one credential holds.
pub const PART_BYTES: usize = 2560;
/// The largest secret this store keeps, across parts.
pub const MAX_SECRET_BYTES: usize = 64 * 1024;

/// Starts a header. `0xFF` never begins UTF-8 text; a binary secret that
/// begins with these bytes is stored in parts, so a header is unambiguous.
const MAGIC: [u8; 4] = [0xFF, b'N', b'P', 1];
const GENERATION_BYTES: usize = 16;
const HEADER_BYTES: usize = MAGIC.len() + GENERATION_BYTES + 4 + 32;
/// Separates a target from its parts' suffix. Targets may not contain it.
const PART_MARK: &str = "/~noli-part/";
/// A reader that keeps finding parts from another write gives up after this
/// many headers.
const READ_ATTEMPTS: usize = 8;

/// The credential operations the part format is built on.
trait Vault {
    fn read(&self, target: &str) -> io::Result<Option<Zeroizing<Vec<u8>>>>;
    fn write(&self, target: &str, blob: &[u8]) -> io::Result<()>;
    /// Whether `target` existed.
    fn delete(&self, target: &str) -> io::Result<bool>;
    /// The targets that start with `prefix`.
    fn names(&self, prefix: &str) -> io::Result<Vec<String>>;
    fn random(&self, bytes: &mut [u8]) -> io::Result<()>;
}

/// Credential Manager itself.
struct Manager;

impl Vault for Manager {
    fn read(&self, target: &str) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
        Ok(crate::windows::cred_read(target).map_err(classify)?.map(|credential| credential.blob))
    }

    fn write(&self, target: &str, blob: &[u8]) -> io::Result<()> {
        crate::windows::cred_write(target, blob).map_err(classify)
    }

    fn delete(&self, target: &str) -> io::Result<bool> {
        crate::windows::cred_delete(target).map_err(classify)
    }

    fn names(&self, prefix: &str) -> io::Result<Vec<String>> {
        crate::windows::cred_names(prefix).map_err(classify)
    }

    fn random(&self, bytes: &mut [u8]) -> io::Result<()> {
        crate::windows::random(bytes)
    }
}

fn classify(error: io::Error) -> io::Error {
    use windows_sys::Win32::Foundation::ERROR_NO_SUCH_LOGON_SESSION;
    if error.raw_os_error() == Some(ERROR_NO_SUCH_LOGON_SESSION as i32) {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows Credential Manager is unavailable in this logon session (for example SSH with key \
             authentication); start Noli from your desktop session or choose the file secret store",
        )
    } else {
        error
    }
}

/// The secret stored as `target`; `None` when there is none.
pub fn read(target: &str) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
    read_in(&Manager, target)
}

/// Stores `secret` as `target` on this machine, replacing any previous one.
/// Callers serialize writes of one target.
pub fn write(target: &str, secret: &[u8]) -> io::Result<()> {
    write_in(&Manager, target, secret)
}

/// Removes `target` and its parts; removing a missing one succeeds.
pub fn delete(target: &str) -> io::Result<()> {
    delete_in(&Manager, target)
}

struct Header {
    generation: [u8; GENERATION_BYTES],
    length: usize,
    digest: [u8; 32],
}

impl Header {
    fn parse(target: &str, blob: &[u8]) -> io::Result<Self> {
        let corrupt = || io::Error::new(io::ErrorKind::InvalidData, format!("Credential Manager: {target} has a malformed part header"));
        if blob.len() != HEADER_BYTES {
            return Err(corrupt());
        }
        let (generation, rest) = blob[MAGIC.len()..].split_at(GENERATION_BYTES);
        let (length, digest) = rest.split_at(4);
        let length = u32::from_le_bytes(length.try_into().map_err(|_| corrupt())?) as usize;
        if length == 0 || length > MAX_SECRET_BYTES {
            return Err(corrupt());
        }
        Ok(Self {
            generation: generation.try_into().map_err(|_| corrupt())?,
            length,
            digest: digest.try_into().map_err(|_| corrupt())?,
        })
    }

    fn bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(HEADER_BYTES);
        bytes.extend_from_slice(&MAGIC);
        bytes.extend_from_slice(&self.generation);
        // At most MAX_SECRET_BYTES, checked before a header is made.
        bytes.extend_from_slice(&(self.length as u32).to_le_bytes());
        bytes.extend_from_slice(&self.digest);
        bytes
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parts_prefix(target: &str) -> String {
    format!("{target}{PART_MARK}")
}

fn generation_prefix(target: &str, generation: &[u8; GENERATION_BYTES]) -> String {
    format!("{}{}/", parts_prefix(target), hex(generation))
}

fn part_name(target: &str, generation: &[u8; GENERATION_BYTES], index: usize) -> String {
    format!("{}{index}", generation_prefix(target, generation))
}

/// Targets are exact names. `*` is refused: Credential Manager's
/// enumeration filter treats it as a wildcard, so a target containing it
/// could reach other targets' parts when they're swept.
fn check_target(target: &str) -> io::Result<()> {
    if target.contains('*') {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Credential Manager targets can't contain '*'"));
    }
    Ok(())
}

/// `vault`'s targets that start with `prefix`, exactly. Credential Manager
/// matches its filter as a pattern and without regard to case, so what it
/// returns is checked again here.
fn names_in(vault: &impl Vault, prefix: &str) -> io::Result<Vec<String>> {
    check_target(prefix)?;
    let mut names = vault.names(prefix)?;
    names.retain(|name| name.starts_with(prefix));
    Ok(names)
}

fn read_in(vault: &impl Vault, target: &str) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
    check_target(target)?;
    let mut torn: Option<Zeroizing<Vec<u8>>> = None;
    for _ in 0..READ_ATTEMPTS {
        let Some(head) = vault.read(target)? else { return Ok(None) };
        if !head.starts_with(&MAGIC) {
            return Ok(Some(head));
        }
        if torn.as_ref().is_some_and(|previous| **previous == *head) {
            // The same header twice with parts that don't match it: no
            // writer is replacing it, so the parts are damaged or missing.
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Credential Manager: {target} is missing parts or they don't match its header"),
            ));
        }
        let header = Header::parse(target, &head)?;
        if let Some(secret) = read_parts(vault, target, &header)? {
            return Ok(Some(secret));
        }
        torn = Some(head);
    }
    Err(io::Error::new(io::ErrorKind::Interrupted, format!("Credential Manager: {target} kept changing while it was read")))
}

/// The parts `header` names, joined; `None` when they don't add up to it.
fn read_parts(vault: &impl Vault, target: &str, header: &Header) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
    // Sized up front: growing would leave unwiped copies behind.
    let mut secret = Zeroizing::new(Vec::with_capacity(header.length));
    for index in 0..header.length.div_ceil(PART_BYTES) {
        let Some(part) = vault.read(&part_name(target, &header.generation, index))? else { return Ok(None) };
        if secret.len() + part.len() > header.length {
            return Ok(None);
        }
        secret.extend_from_slice(&part);
    }
    let complete = secret.len() == header.length && Sha256::digest(&*secret).as_slice() == header.digest;
    Ok(complete.then_some(secret))
}

fn write_in(vault: &impl Vault, target: &str, secret: &[u8]) -> io::Result<()> {
    check_target(target)?;
    if target.contains(PART_MARK) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("Credential Manager targets can't contain {PART_MARK:?}")));
    }
    if secret.len() > MAX_SECRET_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Credential Manager secrets hold at most {MAX_SECRET_BYTES} bytes here; this one has {}", secret.len()),
        ));
    }
    if secret.len() <= PART_BYTES && !secret.starts_with(&MAGIC) {
        vault.write(target, secret)?;
        // Best effort: the next write or delete sweeps what's left.
        let _ = remove_parts(vault, target, None);
        return Ok(());
    }
    let mut generation = [0u8; GENERATION_BYTES];
    vault.random(&mut generation)?;
    let mut header = Header { generation, length: secret.len(), digest: [0; 32] };
    header.digest.copy_from_slice(&Sha256::digest(secret));
    let stored = secret
        .chunks(PART_BYTES)
        .enumerate()
        .try_for_each(|(index, part)| vault.write(&part_name(target, &generation, index), part))
        .and_then(|()| vault.write(target, &header.bytes()));
    if let Err(error) = stored {
        // The old header and its parts are untouched; drop the new parts.
        let _ = remove_generation(vault, target, &generation);
        return Err(error);
    }
    let _ = remove_parts(vault, target, Some(&generation));
    Ok(())
}

fn delete_in(vault: &impl Vault, target: &str) -> io::Result<()> {
    check_target(target)?;
    vault.delete(target)?;
    remove_parts(vault, target, None)
}

/// Removes `target`'s parts except those of generation `keep`.
fn remove_parts(vault: &impl Vault, target: &str, keep: Option<&[u8; GENERATION_BYTES]>) -> io::Result<()> {
    let kept = keep.map(|generation| generation_prefix(target, generation));
    for name in names_in(vault, &parts_prefix(target))? {
        if kept.as_ref().is_none_or(|kept| !name.starts_with(kept.as_str())) {
            vault.delete(&name)?;
        }
    }
    Ok(())
}

fn remove_generation(vault: &impl Vault, target: &str, generation: &[u8; GENERATION_BYTES]) -> io::Result<()> {
    for name in names_in(vault, &generation_prefix(target, generation))? {
        vault.delete(&name)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use windows_sys::Win32::Security::Credentials::{CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC};

    /// A Credential Manager stand-in with Credential Manager's per-credential
    /// limit and its case-insensitive enumeration, a hook that runs before
    /// each read, and a write that can be made to fail.
    #[derive(Default)]
    struct Memory {
        entries: RefCell<BTreeMap<String, Vec<u8>>>,
        before_read: RefCell<Option<Box<dyn FnMut(&Memory, &str)>>>,
        next: RefCell<u8>,
        /// Writes so far, and the one (counted from 1) that fails.
        writes: RefCell<usize>,
        fail_write: RefCell<Option<usize>>,
    }

    impl Vault for Memory {
        fn read(&self, target: &str) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
            let hook = self.before_read.borrow_mut().take();
            if let Some(mut hook) = hook {
                hook(self, target);
                *self.before_read.borrow_mut() = Some(hook);
            }
            Ok(self.entries.borrow().get(target).cloned().map(Zeroizing::new))
        }

        fn write(&self, target: &str, blob: &[u8]) -> io::Result<()> {
            *self.writes.borrow_mut() += 1;
            if *self.fail_write.borrow() == Some(*self.writes.borrow()) {
                return Err(io::Error::other("injected write failure"));
            }
            if blob.len() > PART_BYTES {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
            self.entries.borrow_mut().insert(target.to_owned(), blob.to_vec());
            Ok(())
        }

        fn delete(&self, target: &str) -> io::Result<bool> {
            Ok(self.entries.borrow_mut().remove(target).is_some())
        }

        fn names(&self, prefix: &str) -> io::Result<Vec<String>> {
            let prefix = prefix.to_lowercase();
            Ok(self.entries.borrow().keys().filter(|name| name.to_lowercase().starts_with(&prefix)).cloned().collect())
        }

        fn random(&self, bytes: &mut [u8]) -> io::Result<()> {
            let mut next = self.next.borrow_mut();
            *next += 1;
            bytes.fill(*next);
            Ok(())
        }
    }

    fn secret(length: usize, seed: u8) -> Vec<u8> {
        (0..length).map(|index| (index as u8).wrapping_mul(31).wrapping_add(seed)).collect()
    }

    /// A write that fails at any step, on a part or on the header, leaves
    /// the previous secret readable and none of its own parts behind.
    #[test]
    fn a_write_failing_partway_keeps_the_old_secret_and_leaves_no_parts() {
        let new = secret(8 * 1024, 9);
        let writes = new.len().div_ceil(PART_BYTES) + 1;
        for old in [b"small".to_vec(), secret(6 * 1024, 8)] {
            for failing in 1..=writes {
                let vault = Memory::default();
                write_in(&vault, "codes.noli/token", &old).unwrap();
                let before = vault.entries.borrow().clone();
                *vault.writes.borrow_mut() = 0;
                *vault.fail_write.borrow_mut() = Some(failing);
                assert!(write_in(&vault, "codes.noli/token", &new).is_err(), "write {failing} of {writes} failed");
                assert_eq!(*vault.entries.borrow(), before, "write {failing} of {writes}: only the old secret remains");
                assert_eq!(*read_in(&vault, "codes.noli/token").unwrap().unwrap(), old);
            }
        }
    }

    /// `*` would widen Credential Manager's enumeration filter, so targets
    /// refuse it; and a sweep deletes only names that really start with the
    /// target's part prefix, whatever the enumeration returned.
    #[test]
    fn targets_are_exact_and_sweeps_touch_only_their_own_parts() {
        let vault = Memory::default();
        write_in(&vault, "codes.noli/token-2", &secret(6 * 1024, 1)).unwrap();
        let other = vault.entries.borrow().clone();
        for target in ["codes.noli/token*", "*"] {
            assert_eq!(write_in(&vault, target, b"x").unwrap_err().kind(), io::ErrorKind::InvalidInput);
            assert_eq!(delete_in(&vault, target).unwrap_err().kind(), io::ErrorKind::InvalidInput);
            assert_eq!(read_in(&vault, target).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
        assert_eq!(*vault.entries.borrow(), other);
        // The stand-in's enumeration, like Credential Manager's, ignores case.
        vault.entries.borrow_mut().insert("CODES.NOLI/TOKEN/~noli-part/00/0".into(), b"other".to_vec());
        write_in(&vault, "codes.noli/token", &secret(6 * 1024, 2)).unwrap();
        delete_in(&vault, "codes.noli/token").unwrap();
        assert!(vault.entries.borrow().contains_key("CODES.NOLI/TOKEN/~noli-part/00/0"));
        assert_eq!(*read_in(&vault, "codes.noli/token-2").unwrap().unwrap(), secret(6 * 1024, 1));
    }

    #[test]
    fn records_persist_on_this_machine_only_and_are_bounded() {
        assert_eq!(
            crate::windows::credential_record_persist(b"secret").unwrap(),
            (CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC)
        );
        assert!(crate::windows::credential_record_persist(&[0; PART_BYTES]).is_ok());
        let error = crate::windows::credential_record_persist(&[0; PART_BYTES + 1]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    /// Small secrets stay one plain credential, as before parts existed; a
    /// large one is split, and replacing it with a small one sweeps its parts.
    #[test]
    fn large_secrets_are_split_into_parts_and_replaced_whole() {
        let vault = Memory::default();
        write_in(&vault, "codes.noli/token", b"small").unwrap();
        assert_eq!(vault.entries.borrow().len(), 1);
        assert_eq!(*read_in(&vault, "codes.noli/token").unwrap().unwrap(), b"small");

        let large = secret(10 * 1024 + 7, 1);
        write_in(&vault, "codes.noli/token", &large).unwrap();
        assert_eq!(vault.entries.borrow().len(), 1 + large.len().div_ceil(PART_BYTES));
        assert_eq!(*read_in(&vault, "codes.noli/token").unwrap().unwrap(), large);

        let larger = secret(20 * 1024, 2);
        write_in(&vault, "codes.noli/token", &larger).unwrap();
        assert_eq!(vault.entries.borrow().len(), 1 + larger.len().div_ceil(PART_BYTES), "the old generation is swept");
        assert_eq!(*read_in(&vault, "codes.noli/token").unwrap().unwrap(), larger);

        write_in(&vault, "codes.noli/token", b"small again").unwrap();
        assert_eq!(vault.entries.borrow().keys().collect::<Vec<_>>(), ["codes.noli/token"]);
        write_in(&vault, "codes.noli/token", &large).unwrap();
        delete_in(&vault, "codes.noli/token").unwrap();
        assert!(vault.entries.borrow().is_empty());
        assert_eq!(read_in(&vault, "codes.noli/token").unwrap(), None);

        // A binary secret that looks like a header is stored in parts, so it
        // reads back as itself.
        let lookalike = [&MAGIC[..], b"x"].concat();
        write_in(&vault, "codes.noli/binary", &lookalike).unwrap();
        assert_eq!(*read_in(&vault, "codes.noli/binary").unwrap().unwrap(), lookalike);

        assert_eq!(write_in(&vault, "codes.noli/huge", &secret(MAX_SECRET_BYTES + 1, 0)).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(write_in(&vault, "a/~noli-part/b", b"x").unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    /// A writer that replaces the secret between a reader's header and its
    /// parts never makes the reader return a mix: it reads the new header and
    /// gets the new secret whole.
    #[test]
    fn a_reader_racing_a_writer_gets_one_whole_secret() {
        let vault = Memory::default();
        let old = secret(9 * 1024, 3);
        let new = secret(11 * 1024, 4);
        write_in(&vault, "codes.noli/token", &old).unwrap();
        let replaced = RefCell::new(false);
        let new_copy = new.clone();
        *vault.before_read.borrow_mut() = Some(Box::new(move |vault, target| {
            if target.contains(PART_MARK) && target.ends_with("/1") && !*replaced.borrow() {
                *replaced.borrow_mut() = true;
                write_in(vault, "codes.noli/token", &new_copy).unwrap();
            }
        }));
        assert_eq!(*read_in(&vault, "codes.noli/token").unwrap().unwrap(), new);
    }

    /// A missing part with an unchanged header is damage, reported as such.
    #[test]
    fn a_missing_part_is_reported_not_returned_short() {
        let vault = Memory::default();
        write_in(&vault, "codes.noli/token", &secret(6 * 1024, 5)).unwrap();
        let part = vault.names(&parts_prefix("codes.noli/token")).unwrap().remove(1);
        vault.delete(&part).unwrap();
        assert_eq!(read_in(&vault, "codes.noli/token").unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    /// The real round trip, with a secret large enough to need parts. A
    /// logon session without a vault can't run it, and must report that as
    /// `Unsupported` rather than store elsewhere.
    #[test]
    fn secrets_round_trip_and_stay_on_this_machine() {
        let target = format!("codes.noli.test/{}", std::process::id());
        match write(&target, b"first") {
            Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                assert!(error.to_string().contains("unavailable in this logon session"), "{error}");
                assert_eq!(read(&target).unwrap_err().kind(), io::ErrorKind::Unsupported);
                eprintln!("no Credential Manager in this logon session; checked the typed refusal only");
                return;
            }
            result => result.unwrap(),
        }
        write(&target, b"second").unwrap();
        let stored = crate::windows::cred_read(&target).unwrap().unwrap();
        assert_eq!(*stored.blob, b"second");
        assert_eq!(stored.persist, CRED_PERSIST_LOCAL_MACHINE);
        let large = secret(12 * 1024, 6);
        write(&target, &large).unwrap();
        assert_eq!(*read(&target).unwrap().unwrap(), large);
        assert_eq!(crate::windows::cred_names(&parts_prefix(&target)).unwrap().len(), large.len().div_ceil(PART_BYTES));
        delete(&target).unwrap();
        assert_eq!(read(&target).unwrap(), None);
        assert!(crate::windows::cred_names(&parts_prefix(&target)).unwrap().is_empty());
        delete(&target).unwrap();
    }
}
