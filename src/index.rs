//! Every file on the drives of this PC, by name and size. NTFS keeps a table
//! of them, and reading that is a matter of seconds, where going through the
//! folders would take many minutes. Then its journal tells what changes.
//!
//! Reading the table needs an administrator. Without one, and on other kinds
//! of drives, the size of a folder is counted the slow way, once it is asked
//! for. Nothing here is saved or leaves this PC.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        LazyLock, Mutex, RwLock,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::*,
    Storage::FileSystem::*,
    System::{IO::DeviceIoControl, Ioctl::*, Threading::*},
    UI::Shell::*,
};
use windows_core::HSTRING;

/// The root folder of a drive has this number.
const ROOT: u32 = 5;
const NOBODY: u32 = u32::MAX;
const HERE: u8 = 1;
const FOLDER: u8 = 2;
/// Deeper than that is a ring.
const DEEP: usize = 255;

/// One file or folder; its place in the list is its number in the table.
#[derive(Debug, Clone, Copy)]
struct Entry {
    parent: u32,
    /// Where its name begins in [`Drive::names`]. One byte there is the length.
    name: u32,
    /// Of a folder, everything in it.
    size: u64,
}

const GONE: Entry = Entry { parent: NOBODY, name: 0, size: 0 };

impl Entry {
    const SHIFT: u32 = 62;

    fn new(parent: u32, name: u32, size: u64, folder: bool) -> Self {
        let what = (HERE | if folder { FOLDER } else { 0 }) as u64;
        Self { parent, name, size: size & ((1 << Self::SHIFT) - 1) | (what & 3) << Self::SHIFT }
    }

    fn size(&self) -> u64 {
        self.size & ((1 << Self::SHIFT) - 1)
    }

    fn add(&mut self, by: i64) {
        let new = (self.size() as i64 + by).max(0) as u64;
        self.size = self.size >> Self::SHIFT << Self::SHIFT | new;
    }

    fn here(&self) -> bool {
        self.size >> Self::SHIFT & HERE as u64 != 0
    }

    fn folder(&self) -> bool {
        self.size >> Self::SHIFT & FOLDER as u64 != 0
    }
}

/// What one record of the table says.
#[derive(Debug, Default, PartialEq)]
struct Record {
    /// Of a file with many parts this only holds some; they belong to that one.
    base: Option<u32>,
    folder: bool,
    /// The folder it is in and its name there. A file can have several.
    names: Vec<(u32, String)>,
    size: Option<u64>,
    /// Some of it is in other records.
    parts: bool,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// The end of every sector holds a mark, and what belongs there is in a list.
fn mend(b: &mut [u8]) -> Option<()> {
    let (list, count) = (u16_at(b, 4)? as usize, u16_at(b, 6)? as usize);
    let mark = u16_at(b, list)?;
    for i in 1..count {
        let (from, to) = (list + i * 2, i * 512 - 2);
        if u16_at(b, to)? != mark {
            return None;
        }
        let real: [u8; 2] = b.get(from..from + 2)?.try_into().ok()?;
        b[to..to + 2].copy_from_slice(&real);
    }
    Some(())
}

fn parse(b: &[u8]) -> Option<Record> {
    if b.get(..4)? != b"FILE" {
        return None;
    }
    let flags = u16_at(b, 0x16)?;
    if flags & 1 == 0 {
        return None;
    }
    let base = u64_at(b, 0x20)?;
    let mut r = Record { base: (base != 0).then_some(base as u32), folder: flags & 2 != 0, ..Default::default() };
    let mut at = u16_at(b, 0x14)? as usize;
    for _ in 0..200 {
        let Some(kind) = u32_at(b, at) else { break };
        let Some(long) = u32_at(b, at + 4).map(|l| l as usize).filter(|l| (16..=b.len()).contains(l)) else { break };
        let a = b.get(at..(at + long).min(b.len()))?;
        let far = a[8] != 0;
        match kind {
            0x20 => r.parts = true,
            0x30 if !far => {
                let v = a.get(u16_at(a, 0x14)? as usize..)?;
                let (n, space) = (*v.get(0x40)? as usize, *v.get(0x41)?);
                // The short name from the days of DOS is not its name.
                if space != 2 {
                    let text: Vec<u16> = v.get(0x42..0x42 + n * 2)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    r.names.push((u64_at(v, 0)? as u32, String::from_utf16_lossy(&text)));
                }
            }
            // Only the unnamed stream, and of a long one only its beginning.
            0x80 if a[9] == 0 => {
                if !far {
                    r.size = Some(u32_at(a, 0x10)? as u64);
                } else if u64_at(a, 0x10)? == 0 {
                    r.size = Some(u64_at(a, 0x30)?);
                }
            }
            0xffff_ffff => break,
            _ => {}
        }
        at += long;
    }
    Some(r)
}

struct Drive {
    letter: char,
    serial: u32,
    all: Vec<Entry>,
    names: Vec<u8>,
    /// More names of the same file, in other folders. Windows is full of them.
    links: HashMap<u32, Vec<Entry>>,
}

static DRIVES: RwLock<Vec<Drive>> = RwLock::new(Vec::new());
static ON: AtomicBool = AtomicBool::new(false);
static RUNS: AtomicBool = AtomicBool::new(false);

/// As long as it fits into a byte, cut between two letters.
fn short(name: &str) -> &str {
    &name[..name.floor_char_boundary(255)]
}

impl Drive {
    fn keep(&mut self, name: &str) -> u32 {
        let (at, name) = (self.names.len() as u32, short(name));
        self.names.push(name.len() as u8);
        self.names.extend(name.as_bytes());
        at
    }

    fn name(&self, e: &Entry) -> &str {
        let at = e.name as usize;
        let n = self.names[at] as usize;
        std::str::from_utf8(&self.names[at + 1..at + 1 + n]).unwrap_or_default()
    }

    /// One of its records while the table is read; there may be more.
    fn add(&mut self, i: u32, names: &[(u32, String)], size: u64, folder: bool) {
        for (parent, name) in names {
            let e = Entry::new(*parent, self.keep(name), size, folder);
            if self.all.get(i as usize).is_some_and(|o| o.here() && o.parent != NOBODY) {
                self.links.entry(i).or_default().push(e);
            } else {
                self.put(i, e);
            }
        }
        if self.all.get(i as usize).is_none_or(|e| !e.here()) {
            // Its name is in another record.
            self.put(i, Entry::new(NOBODY, 0, size, folder));
        }
        let all = self.all[i as usize..].first_mut().into_iter().chain(self.links.get_mut(&i).into_iter().flatten());
        all.for_each(|e| *e = Entry::new(e.parent, e.name, size, folder));
    }

    /// What each folder holds, once all files are known.
    fn sum(&mut self) {
        for e in self.all.iter_mut().filter(|e| e.folder()) {
            *e = Entry::new(e.parent, e.name, 0, true);
        }
        for i in 0..self.all.len() {
            let e = self.all[i];
            if e.here() && !e.folder() {
                self.lift(e.parent, e.size() as i64);
            }
        }
        let more: Vec<Entry> = self.links.values().flatten().copied().collect();
        more.iter().filter(|e| !e.folder()).for_each(|e| self.lift(e.parent, e.size() as i64));
    }

    fn get(&self, i: u32) -> Option<&Entry> {
        self.all.get(i as usize).filter(|e| e.here())
    }

    fn put(&mut self, i: u32, e: Entry) {
        if i as usize >= self.all.len() {
            self.all.resize(i as usize + 1, GONE);
        }
        self.all[i as usize] = e;
    }

    /// Count something into all folders above.
    fn lift(&mut self, mut at: u32, by: i64) {
        for _ in 0..DEEP {
            if at == NOBODY || by == 0 {
                return;
            }
            let Some(e) = self.all.get_mut(at as usize) else { return };
            e.add(by);
            at = if at == ROOT { NOBODY } else { e.parent };
        }
    }

    /// All places it is in.
    fn places(&self, i: u32) -> impl Iterator<Item = &Entry> {
        self.get(i).into_iter().chain(self.links.get(&i).into_iter().flatten())
    }

    fn take(&mut self, i: u32) {
        let old: Vec<Entry> = self.places(i).copied().collect();
        for e in old {
            self.lift(e.parent, -(e.size() as i64));
        }
        if let Some(e) = self.all.get_mut(i as usize) {
            *e = GONE;
        }
        self.links.remove(&i);
    }

    /// A file is new, or something about it is.
    fn change(&mut self, i: u32, new: Option<Record>) {
        let Some(new) = new.filter(|r| !r.names.is_empty()) else { return self.take(i) };
        if i == ROOT {
            return;
        }
        let old: Vec<Entry> = self.places(i).copied().collect();
        // What is in a folder stays in it.
        let size = match old.first() {
            Some(o) if new.folder == o.folder() && (new.folder || new.size.is_none()) => o.size(),
            _ if new.folder => 0,
            _ => new.size.unwrap_or(0),
        };
        let all: Vec<Entry> = new
            .names
            .iter()
            .map(|(parent, name)| {
                let same = old.iter().find(|o| self.name(o) == short(name)).map(|o| o.name);
                Entry::new(*parent, same.unwrap_or_else(|| self.keep(name)), size, new.folder)
            })
            .collect();
        if let ([o], [n]) = (&old[..], &all[..])
            && o.parent == n.parent
        {
            self.lift(n.parent, size as i64 - o.size() as i64);
        } else {
            self.take(i);
            all.iter().for_each(|e| self.lift(e.parent, size as i64));
        }
        self.put(i, all[0]);
        if all.len() > 1 {
            self.links.insert(i, all[1..].to_vec());
        }
    }

    /// The numbers of its folders, from the top, and its own.
    fn way(&self, i: u32) -> Option<Vec<u32>> {
        let (mut way, mut at) = (vec![i], i);
        while at != ROOT {
            at = self.get(at)?.parent;
            way.push(at);
            if way.len() > DEEP {
                return None;
            }
        }
        way.reverse();
        Some(way)
    }

    fn path(&self, e: &Entry) -> Option<String> {
        let mut out = format!("{}:", self.letter);
        for i in &self.way(e.parent)?[1..] {
            out.push('\\');
            out.push_str(self.name(self.get(*i)?));
        }
        out.push('\\');
        out.push_str(self.name(e));
        Some(out)
    }

    /// Every name once, and none that is no longer anybody's. Half of all
    /// files have the name of another one.
    fn tidy(&mut self) {
        let mut names = vec![0u8];
        let mut seen = HashMap::<u64, u32, Same>::default();
        let old = std::mem::take(&mut self.names);
        for e in self.all.iter_mut().filter(|e| e.here()).chain(self.links.values_mut().flatten()) {
            let name = &old[e.name as usize..e.name as usize + 1 + old[e.name as usize] as usize];
            e.name = match seen.get(&hash(name)) {
                Some(at) if names[*at as usize..].starts_with(name) => *at,
                _ => {
                    let at = names.len() as u32;
                    names.extend_from_slice(name);
                    seen.insert(hash(name), at);
                    at
                }
            };
        }
        names.shrink_to_fit();
        self.names = names;
    }
}

fn hash(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325, |h, c| (h ^ *c as u64).wrapping_mul(0x100_0000_01b3))
}

/// For keys that are good numbers already.
#[derive(Default)]
struct Plain(u64);
type Same = std::hash::BuildHasherDefault<Plain>;

impl std::hash::Hasher for Plain {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, b: &[u8]) {
        self.0 = hash(b);
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
}

struct Handle(HANDLE);

// A handle of a file may be used from any thread.
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn open(path: &str, rights: u32, flags: FILE_FLAGS_AND_ATTRIBUTES) -> Result<Handle> {
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    Ok(Handle(unsafe { CreateFileW(&HSTRING::from(path), rights, share, None, OPEN_EXISTING, flags, None)? }))
}

fn ask<I, O: Default>(h: &Handle, code: u32, input: Option<&I>) -> Result<O> {
    let mut out = O::default();
    unsafe {
        let i = input.map(|i| i as *const I as *const _);
        DeviceIoControl(h.0, code, i, input.map_or(0, |_| size_of::<I>() as u32), Some(&mut out as *mut O as _), size_of::<O>() as u32, None, None)?;
    }
    Ok(out)
}

/// Where the table lies on the drive: byte and length of each part.
fn places(letter: char, cluster: u64) -> Result<Vec<(u64, u64)>> {
    let table = open(&format!(r"\\.\{letter}:\$MFT"), FILE_READ_ATTRIBUTES.0 | SYNCHRONIZE.0, FILE_FLAG_BACKUP_SEMANTICS)?;
    let (mut out, mut from) = (Vec::new(), 0i64);
    loop {
        let mut b = vec![0u64; 2 + 2 * 512];
        let more = unsafe {
            DeviceIoControl(table.0, FSCTL_GET_RETRIEVAL_POINTERS, Some(&from as *const i64 as _), 8, Some(b.as_mut_ptr() as _), (b.len() * 8) as u32, None, None)
        };
        if let Err(e) = &more
            && e.code() != ERROR_MORE_DATA.to_hresult()
        {
            return Err(more.unwrap_err().into());
        }
        let mut begin = b[1];
        for p in b[2..].chunks_exact(2).take(b[0] as u32 as usize) {
            if p[1] as i64 >= 0 {
                out.push((p[1] * cluster, (p[0] - begin) * cluster));
            }
            begin = p[0];
        }
        from = begin as i64;
        if more.is_ok() {
            return Ok(out);
        }
    }
}

struct Live {
    letter: char,
    drive: Handle,
    journal: u64,
    next: i64,
    record: usize,
}

/// Read the whole table of a drive.
fn read(letter: char) -> Result<(Drive, Live)> {
    let h = open(&format!(r"\\.\{letter}:"), GENERIC_READ.0, FILE_FLAG_NO_BUFFERING)?;
    let about: NTFS_VOLUME_DATA_BUFFER = ask::<(), _>(&h, FSCTL_GET_NTFS_VOLUME_DATA, None)?;
    // First the journal, so nothing is missed meanwhile.
    let j: USN_JOURNAL_DATA_V0 = ask::<(), _>(&h, FSCTL_QUERY_USN_JOURNAL, None).context("it keeps no journal")?;
    let record = about.BytesPerFileRecordSegment as usize;
    anyhow::ensure!((512..=65536).contains(&record), "records of {record} bytes");
    let count = about.MftValidDataLength as usize / record;
    let mut d = Drive { letter, serial: about.VolumeSerialNumber as u32, all: Vec::with_capacity(count + count / 16), names: Vec::with_capacity(count * 24), links: HashMap::new() };
    d.names.push(0);
    const STEP: usize = 1 << 20;
    // Without the cache of Windows, which this would fill, a buffer has to
    // begin where a page does.
    let mut room = vec![0u8; STEP + 4096];
    let begin = room.as_ptr().align_offset(4096);
    let b = &mut room[begin..begin + STEP];
    let (mut i, mut extra) = (0u32, Vec::new());
    'all: for (at, long) in places(letter, about.BytesPerCluster as u64)? {
        unsafe { SetFilePointerEx(h.0, at as i64, None, FILE_BEGIN)? };
        let mut left = long as usize;
        while left > 0 {
            let want = left.min(STEP);
            let mut got = 0;
            unsafe { ReadFile(h.0, Some(&mut b[..want]), Some(&mut got), None)? };
            anyhow::ensure!(got as usize == want, "the table ends early");
            left -= want;
            for r in b[..want].chunks_exact_mut(record) {
                if i as usize >= count {
                    break 'all;
                }
                if &r[..4] == b"FILE"
                    && mend(r).is_some()
                    && let Some(p) = parse(r)
                {
                    if let Some(of) = p.base {
                        if p.size.is_some() || !p.names.is_empty() {
                            extra.push((of, p));
                        }
                    } else {
                        d.add(i, &p.names, p.size.unwrap_or(0), p.folder);
                    }
                }
                i += 1;
            }
            if !ON.load(SeqCst) {
                anyhow::bail!("switched off");
            }
        }
    }
    for (of, p) in extra {
        let Some(size) = d.all.get(of as usize).map(|e| e.size().max(p.size.unwrap_or(0))) else { continue };
        d.add(of, &p.names, size, d.all[of as usize].folder());
    }
    d.sum();
    d.tidy();
    Ok((d, Live { letter, drive: h, journal: j.UsnJournalID, next: j.NextUsn, record }))
}

impl Live {
    /// One file, as the table has it now.
    fn look(&self, i: u32) -> Option<Record> {
        let mut out = vec![0u64; (self.record + 16).div_ceil(8)];
        unsafe {
            let want = i as i64;
            DeviceIoControl(self.drive.0, FSCTL_GET_NTFS_FILE_RECORD, Some(&want as *const i64 as _), 8, Some(out.as_mut_ptr() as _), (out.len() * 8) as u32, None, None).ok()?;
        }
        let b = unsafe { std::slice::from_raw_parts(out.as_ptr() as *const u8, out.len() * 8) };
        // For one that is gone it gives the one before it.
        if u64_at(b, 0)? as u32 != i {
            return None;
        }
        let mut r = parse(b.get(12..12 + self.record)?)?;
        if r.base.is_some() {
            return None;
        }
        if r.parts && !r.folder && r.size.is_none() {
            r.size = self.ask_size(u64_at(b, 0)?);
        }
        Some(r)
    }

    fn ask_size(&self, id: u64) -> Option<u64> {
        unsafe {
            let d = FILE_ID_DESCRIPTOR { dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32, Type: FileIdType, Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: id as i64 } };
            let h = Handle(OpenFileById(self.drive.0, &d, FILE_READ_ATTRIBUTES.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, FILE_FLAGS_AND_ATTRIBUTES(0)).ok()?);
            let mut n = 0;
            GetFileSizeEx(h.0, &mut n).ok()?;
            Some(n as u64)
        }
    }

    /// The numbers of what changed since the last time.
    fn news(&mut self, b: &mut [u64]) -> Result<HashSet<u32>> {
        const WHAT: u32 = USN_REASON_FILE_CREATE | USN_REASON_FILE_DELETE | USN_REASON_RENAME_NEW_NAME | USN_REASON_DATA_EXTEND | USN_REASON_DATA_TRUNCATION | USN_REASON_DATA_OVERWRITE | USN_REASON_HARD_LINK_CHANGE;
        let mut out = HashSet::new();
        loop {
            let q = READ_USN_JOURNAL_DATA_V0 { StartUsn: self.next, ReasonMask: WHAT, ReturnOnlyOnClose: 0, Timeout: 0, BytesToWaitFor: 0, UsnJournalID: self.journal };
            let mut got = 0;
            unsafe {
                DeviceIoControl(self.drive.0, FSCTL_READ_USN_JOURNAL, Some(&q as *const _ as _), size_of_val(&q) as u32, Some(b.as_mut_ptr() as _), size_of_val(b) as u32, Some(&mut got), None)?;
            }
            let all = unsafe { std::slice::from_raw_parts(b.as_ptr() as *const u8, got as usize) };
            let next = u64_at(all, 0).context("no answer")? as i64;
            let mut at = 8;
            while let Some(long) = u32_at(all, at).filter(|l| *l > 0) {
                out.extend(u64_at(all, at + 8).map(|i| i as u32));
                at += long as usize;
            }
            if next == self.next || got <= 8 {
                self.next = next;
                return Ok(out);
            }
            self.next = next;
        }
    }
}

/// Whether it is kept at all. Costs memory, so only while something needs it.
pub fn configure(on: bool) {
    ON.store(on, SeqCst);
    if on && !RUNS.swap(true, SeqCst) {
        crate::load::spawn(run);
    }
}

fn letters() -> Vec<char> {
    let all = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .filter(|c| {
            let root = HSTRING::from(format!("{c}:\\"));
            let mut kind = [0u16; 16];
            all >> (*c as u32 - 'A' as u32) & 1 != 0
                && unsafe { GetDriveTypeW(&root) } == 3 // DRIVE_FIXED
                && unsafe { GetVolumeInformationW(&root, None, None, None, None, Some(&mut kind)) }.is_ok()
                && String::from_utf16_lossy(&kind).starts_with("NTFS")
        })
        .collect()
}

fn run() {
    // Games come first, also at the disk.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
    let mut live = Vec::new();
    for c in letters() {
        let t = Instant::now();
        match read(c) {
            Ok((d, l)) => {
                let mb = (d.all.len() * size_of::<Entry>() + d.names.len()) >> 20;
                log::info!("index: {} files on {c}: in {:.1} s, {mb} MB", d.all.iter().filter(|e| e.here()).count(), t.elapsed().as_secs_f32());
                DRIVES.write().unwrap().push(d);
                live.push(l);
            }
            Err(e) => log::info!("index: not {c}: {e:#}"),
        }
    }
    let mut b = vec![0u64; 8 << 10];
    let mut tidied = Instant::now();
    while ON.load(SeqCst) && !live.is_empty() {
        live.retain_mut(|l| match l.news(&mut b) {
            Ok(new) => {
                if !new.is_empty() {
                    let all: Vec<_> = new.into_iter().map(|i| (i, l.look(i))).collect();
                    if let Some(d) = DRIVES.write().unwrap().iter_mut().find(|d| d.letter == l.letter) {
                        // Folders first, or a file would have nobody to count it.
                        let (folders, files): (Vec<_>, Vec<_>) = all.into_iter().partition(|a| a.1.as_ref().is_some_and(|r| r.folder));
                        folders.into_iter().chain(files).for_each(|(i, r)| d.change(i, r));
                    }
                }
                true
            }
            Err(e) => {
                // It was taken out, or so much happened that the journal forgot.
                log::info!("index: {}: is left alone: {e:#}", l.letter);
                DRIVES.write().unwrap().retain(|d| d.letter != l.letter);
                false
            }
        });
        if tidied.elapsed() > Duration::from_secs(1800) {
            tidied = Instant::now();
            DRIVES.write().unwrap().iter_mut().for_each(Drive::tidy);
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    *DRIVES.write().unwrap() = Vec::new();
    RUNS.store(false, SeqCst);
}

/// Serial number of the drive and number of the file.
fn number(path: &Path) -> Option<(u32, u32)> {
    let h = open(path.to_str()?, FILE_READ_ATTRIBUTES.0, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).ok()?;
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(h.0, &mut i).ok()? };
    Some((i.dwVolumeSerialNumber, i.nFileIndexLow))
}

/// What a folder holds, if that is known without counting.
fn known(folder: &Path) -> Option<u64> {
    let (serial, i) = number(folder)?;
    let drives = DRIVES.read().unwrap();
    let d = drives.iter().find(|d| d.serial == serial)?;
    d.get(i).filter(|e| e.folder()).map(Entry::size)
}

/// Counted by going through it. None when that takes too long.
fn count(folder: &Path, until: Instant) -> Option<u64> {
    let (mut sum, mut left) = (0, vec![folder.to_path_buf()]);
    while let Some(f) = left.pop() {
        if Instant::now() > until {
            return None;
        }
        unsafe {
            let mut d = WIN32_FIND_DATAW::default();
            let all = HSTRING::from(f.join("*").as_os_str());
            let Ok(h) = FindFirstFileExW(&all, FindExInfoBasic, &mut d as *mut _ as _, FindExSearchNameMatch, None, FIND_FIRST_EX_LARGE_FETCH) else { continue };
            loop {
                let a = d.dwFileAttributes;
                if a & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
                    sum += (d.nFileSizeHigh as u64) << 32 | d.nFileSizeLow as u64;
                } else if a & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 {
                    let n = d.cFileName.iter().position(|c| *c == 0).unwrap_or(0);
                    let name = String::from_utf16_lossy(&d.cFileName[..n]);
                    if name != "." && name != ".." {
                        left.push(f.join(name));
                    }
                }
                if FindNextFileW(h, &mut d).is_err() {
                    break;
                }
            }
            let _ = FindClose(h);
        }
    }
    Some(sum)
}

/// Folders that were counted, when, and which still are to be.
static COUNTED: LazyLock<Mutex<HashMap<PathBuf, (Instant, u64)>>> = LazyLock::new(Default::default);
static WANTED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Everything in a folder, in bytes. If it has to be counted first, Explorer
/// is told to ask again.
pub fn size(folder: &Path) -> Option<u64> {
    if let Some(n) = known(folder) {
        return Some(n);
    }
    // Somewhere on the network that would keep others waiting.
    if folder.to_str()?.starts_with(r"\\") {
        return None;
    }
    if let Some((at, n)) = COUNTED.lock().unwrap().get(folder)
        && at.elapsed() < Duration::from_secs(60)
    {
        return Some(*n);
    }
    let mut w = WANTED.lock().unwrap();
    if !w.iter().any(|f| f == folder) {
        w.push(folder.into());
        if w.len() == 1 {
            crate::load::spawn(count_all);
        }
    }
    None
}

fn count_all() {
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    loop {
        // The last one asked for is the one that is seen.
        let Some(f) = WANTED.lock().unwrap().last().cloned() else { return };
        let n = count(&f, Instant::now() + Duration::from_secs(20));
        if let Some(n) = n {
            let mut c = COUNTED.lock().unwrap();
            if c.len() > 2000 {
                c.clear();
            }
            c.insert(f.clone(), (Instant::now(), n));
        }
        if n.is_some() {
            let path = HSTRING::from(f.as_os_str());
            unsafe { SHChangeNotify(SHCNE_UPDATEITEM, SHCNF_PATHW, Some(path.as_ptr() as _), None) };
        }
        let mut w = WANTED.lock().unwrap();
        w.retain(|o| *o != f);
        if w.is_empty() {
            return;
        }
    }
}

/// A file or folder that was searched for.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub name: String,
    pub path: String,
    pub folder: bool,
    pub size: u64,
}

/// Whether a word is in a name, for letters of our alphabet, without a copy.
fn has(name: &[u8], word: &[u8]) -> bool {
    let (small, large) = (word[0], word[0].to_ascii_uppercase());
    name.len() >= word.len()
        && (0..=name.len() - word.len()).any(|i| (name[i] == small || name[i] == large) && name[i..i + word.len()].eq_ignore_ascii_case(word))
}

/// Small letters without accents, which nobody types when searching.
pub fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .map(|c| match c {
            'ά' => 'α',
            'έ' => 'ε',
            'ή' => 'η',
            'ί' | 'ϊ' | 'ΐ' => 'ι',
            'ό' => 'ο',
            'ύ' | 'ϋ' | 'ΰ' => 'υ',
            'ώ' => 'ω',
            'ς' => 'σ',
            c => c,
        })
        .collect()
}

/// The best first: names that are it, that begin with it, that have a word
/// beginning with it. Short ones before long ones. `n` is folded already.
fn rank(n: &str, whole: &str, first: &str) -> u32 {
    let stem = n.rsplit_once('.').map_or(n, |s| s.0);
    let k = if n == whole || stem == whole {
        0
    } else if n.starts_with(whole) {
        1
    } else if whole.len() > first.len() && n.contains(whole) {
        2
    } else if n.starts_with(first) {
        3
    } else if n.match_indices(first).any(|(i, _)| !n[..i].ends_with(char::is_alphanumeric)) {
        4
    } else {
        5
    };
    k << 16 | n.len() as u32
}

/// The words somebody typed, ready to compare.
struct Words {
    whole: String,
    first: String,
    /// The longest first; it is in the fewest names.
    all: Vec<String>,
    plain: bool,
}

impl Words {
    fn new(typed: &str) -> Option<Self> {
        let mut all: Vec<String> = fold(typed).split_whitespace().take(8).map(Into::into).collect();
        let (first, whole) = (all.first()?.clone(), all.join(" "));
        all.sort_by_key(|w| std::cmp::Reverse(w.len()));
        Some(Self { plain: all.iter().all(|w| w.is_ascii()), whole, first, all })
    }

    /// How well a name fits, the least is the best. `room` saves a copy.
    fn fits(&self, name: &[u8], room: &mut [u8; 256]) -> Option<u32> {
        if self.plain && name.is_ascii() {
            if !self.all.iter().all(|w| has(name, w.as_bytes())) {
                return None;
            }
            let n = &mut room[..name.len()];
            n.copy_from_slice(name);
            n.make_ascii_lowercase();
            return Some(rank(std::str::from_utf8(n).ok()?, &self.whole, &self.first));
        }
        if name.is_ascii() {
            return None;
        }
        let n = fold(std::str::from_utf8(name).ok()?);
        self.all.iter().all(|w| n.contains(w.as_str())).then(|| rank(&n, &self.whole, &self.first))
    }
}

/// Files and folders with these words in their name, somewhere in `folder` or
/// anywhere. None while the drives are not known.
pub fn find(typed: &str, folder: Option<&Path>, dull: impl Fn(&str) -> bool, most: usize) -> Option<Vec<Found>> {
    let Some(words) = Words::new(typed) else { return Some(Vec::new()) };
    let inside = match folder {
        Some(f) => Some(number(f)?),
        None => None,
    };
    let drives = DRIVES.read().unwrap();
    let (mut all, mut looked) = (Vec::new(), false);
    for d in drives.iter() {
        if inside.is_some_and(|i| i.0 != d.serial) {
            continue;
        }
        looked = true;
        let look = |e: &Entry, room: &mut _| {
            let at = e.name as usize;
            words.fits(&d.names[at + 1..at + 1 + d.names[at] as usize], room)
        };
        std::thread::scope(|s| {
            let jobs: Vec<_> = d
                .all
                .chunks(d.all.len().div_ceil(6).max(1))
                .map(|part| {
                    s.spawn(move || {
                        let mut room = [0; 256];
                        part.iter().filter(|e| e.here()).filter_map(|e| Some((look(e, &mut room)?, e, d))).collect::<Vec<_>>()
                    })
                })
                .collect();
            all.extend(d.links.values().flatten().filter_map(|e| Some((look(e, &mut [0; 256])?, e, d))));
            all.extend(jobs.into_iter().flat_map(|j| j.join().unwrap_or_default()));
        });
    }
    if !looked {
        return None;
    }
    let mut found = Vec::new();
    // Sorting a million to show eight would take longer than finding them.
    let (mut rest, mut step) = (&mut all[..], 1000);
    while !rest.is_empty() && found.len() < most {
        let n = step.min(rest.len());
        if n < rest.len() {
            rest.select_nth_unstable_by_key(n, |h| h.0);
        }
        let (now, later) = rest.split_at_mut(n);
        now.sort_by_key(|h| h.0);
        for (_, e, d) in now {
            if inside.is_some_and(|(_, top)| d.way(e.parent).is_none_or(|w| !w.contains(&top))) {
                continue;
            }
            let Some(path) = d.path(e).filter(|p| !dull(p)) else { continue };
            found.push(Found { name: d.name(e).into(), path, folder: e.folder(), size: e.size() });
            if found.len() >= most {
                break;
            }
        }
        (rest, step) = (later, step * 4);
    }
    Some(found)
}

/// A size the way people say it.
pub fn say(bytes: u64) -> String {
    let mut n = bytes as f64;
    for unit in ["bytes", "KB", "MB", "GB"] {
        if n < 1000.0 {
            return if unit == "bytes" { format!("{n:.0} {unit}") } else if n < 10.0 { format!("{n:.2} {unit}") } else { format!("{n:.1} {unit}").replace(".0 ", " ") };
        }
        n /= 1024.0;
    }
    format!("{n:.2} TB")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(parent: u32, name: &str, size: Option<u64>) -> Option<Record> {
        Some(Record { names: vec![(parent, name.into())], size, folder: size.is_none(), ..Default::default() })
    }

    fn small() -> Drive {
        let mut d = Drive { letter: 'X', serial: 7, all: Vec::new(), names: vec![0], links: HashMap::new() };
        d.put(ROOT, Entry::new(ROOT, 0, 0, true));
        d.change(10, rec(ROOT, "Games", None));
        d.change(11, rec(10, "Minecraft", None));
        d.change(12, rec(11, "world.zip", Some(5000)));
        d.change(13, rec(10, "notes.txt", Some(100)));
        d
    }

    fn path(d: &Drive, i: u32) -> Option<String> {
        d.path(d.get(i)?)
    }

    fn sizes(d: &Drive) -> [u64; 3] {
        [ROOT, 10, 11].map(|i| d.get(i).map_or(0, |e| e.size()))
    }

    #[test]
    fn folders_know_what_they_hold() {
        let mut d = small();
        assert_eq!(sizes(&d), [5100, 5100, 5000]);
        assert_eq!(path(&d, 12).unwrap(), r"X:\Games\Minecraft\world.zip");
        // It grows, moves with its folder, and goes.
        d.change(12, rec(11, "world.zip", Some(6000)));
        assert_eq!(sizes(&d), [6100, 6100, 6000]);
        d.change(11, rec(ROOT, "Blocks", None));
        assert_eq!((sizes(&d), path(&d, 12).unwrap()), ([6100, 100, 6000], r"X:\Blocks\world.zip".into()));
        d.change(12, None);
        assert_eq!(sizes(&d), [100, 100, 0]);
        d.change(12, None);
        assert_eq!(sizes(&d), [100, 100, 0]);
    }

    #[test]
    fn old_names_are_dropped() {
        let mut d = small();
        for i in 0..200_000 {
            d.change(13, rec(10, &format!("notes {i}.txt"), Some(100)));
        }
        let before = d.names.len();
        d.tidy();
        assert!(before > 3_000_000 && d.names.len() < 100, "{before} {}", d.names.len());
        assert_eq!(path(&d, 13).unwrap(), r"X:\Games\notes 199999.txt");
    }

    #[test]
    fn rings_do_not_hang() {
        let mut d = small();
        d.change(10, rec(11, "Games", None));
        d.change(12, rec(11, "world.zip", Some(1)));
        assert_eq!(path(&d, 12), None);
    }

    #[test]
    fn a_file_in_two_folders_counts_in_both() {
        let mut d = small();
        let mut two = rec(11, "world.zip", Some(5000)).unwrap();
        two.names.push((10, "same.zip".into()));
        d.change(12, Some(two));
        assert_eq!(sizes(&d), [10100, 10100, 5000]);
        d.change(12, rec(10, "same.zip", Some(4000)));
        assert_eq!((sizes(&d), path(&d, 12).unwrap()), ([4100, 4100, 0], r"X:\Games\same.zip".into()));
        // The same while the table is read, where the second name comes late.
        let mut d = small();
        d.add(20, &[], 300, false);
        d.add(20, &[(10, "a".into())], 300, false);
        d.add(20, &[(11, "b".into())], 300, false);
        d.sum();
        assert_eq!(sizes(&d), [5700, 5700, 5300]);
    }

    #[test]
    fn the_best_name_comes_first() {
        let fits = |typed: &str, name: &str| Words::new(typed).unwrap().fits(name.as_bytes(), &mut [0; 256]);
        let mut all = ["my world notes.txt", "underworld.png", "world.zip", "WorldEdit.jar", "hello world.txt"];
        all.sort_by_key(|n| fits("World", n));
        assert_eq!(all, ["world.zip", "WorldEdit.jar", "hello world.txt", "my world notes.txt", "underworld.png"]);
        assert!(fits("διακοπες", "Διακοπές 2026.jpg").is_some() && fits("2026", "Διακοπές 2026.jpg").is_some());
        assert!(fits("notes my", "my world notes.txt").is_some());
        assert!(fits("world", "wor").is_none() && fits("διακοπες", "world").is_none());
    }

    #[test]
    fn sizes_are_short() {
        assert_eq!([0, 999, 1000, 5 << 20, 1536 << 20, 84 << 30].map(say), ["0 bytes", "999 bytes", "0.98 KB", "5.00 MB", "1.50 GB", "84 GB"]);
    }

    #[test]
    fn counts_a_folder() {
        let dir = std::env::temp_dir().join("rustpaper-count");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("one"), vec![1; 700]).unwrap();
        std::fs::write(dir.join("a/b/two"), vec![1; 9000]).unwrap();
        let soon = Instant::now() + Duration::from_secs(5);
        assert_eq!((count(&dir, soon), count(&dir, Instant::now() - Duration::from_millis(1))), (Some(9700), None));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Needs an administrator: `cargo test -- --ignored reads_the_real_drive`.
    #[test]
    #[ignore]
    fn reads_the_real_drive() {
        ON.store(true, SeqCst);
        let t = Instant::now();
        let (d, mut live) = read('C').unwrap();
        let here = d.all.iter().filter(|e| e.here()).count();
        println!("{here} files of {} in {:.2} s, {} MB", d.all.len(), t.elapsed().as_secs_f32(), (d.all.len() * 16 + d.names.len()) >> 20);
        println!("{} files with more names", d.links.len());
        DRIVES.write().unwrap().push(d);
        let music = std::env::var("USERPROFILE").unwrap() + r"\Desktop";
        for f in [music.as_str(), r"C:\Program Files\Common Files", r"C:\Windows\Fonts"] {
            let f = Path::new(f);
            let t = Instant::now();
            let fast = known(f);
            println!("{f:?} {fast:?} in {:?}, counted {:?}", t.elapsed(), count(f, Instant::now() + Duration::from_secs(20)));
        }
        for (q, f) in [("rustpaper", None), ("world", None), ("readme md", None), ("arial", Some(Path::new(r"C:\Windows\Fonts"))), ("διακοπες", None), ("a", None)] {
            let t = Instant::now();
            let all = find(q, f, |_| false, 5).unwrap();
            println!("{q}: {:?} {:?}", t.elapsed(), all.iter().map(|a| a.path.as_str()).collect::<Vec<_>>());
        }
        // A new file is known, and gone again.
        let dir = std::env::temp_dir().join("rustpaper-index");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("something new.bin"), vec![7; 123_456]).unwrap();
        let mut b = vec![0u64; 8 << 10];
        let mut update = |live: &mut Live| {
            let t = Instant::now();
            let new = live.news(&mut b).unwrap();
            let n = new.len();
            let all: Vec<_> = new.into_iter().map(|i| (i, live.look(i))).collect();
            let mut drives = DRIVES.write().unwrap();
            let (folders, files): (Vec<_>, Vec<_>) = all.into_iter().partition(|a| a.1.as_ref().is_some_and(|r| r.folder));
            folders.into_iter().chain(files).for_each(|(i, r)| drives[0].change(i, r));
            println!("{n} changes in {:?}", t.elapsed());
        };
        update(&mut live);
        assert_eq!(known(&dir), Some(123_456));
        assert_eq!(find("something new", Some(&dir), |_| false, 5).unwrap().len(), 1);
        std::fs::remove_file(dir.join("something new.bin")).unwrap();
        update(&mut live);
        assert_eq!(known(&dir), Some(0));
        std::fs::remove_dir_all(&dir).unwrap();
        DRIVES.write().unwrap().clear();
    }
}
