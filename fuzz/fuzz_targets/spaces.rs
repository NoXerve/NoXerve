//! Storage spaces (crates/noxerve-runtime/src/spaces): any sequence of
//! operations a worker could make on its files, with any paths, over the
//! memory backend. Nothing may panic, a space never holds more than its
//! size, and once every handle is closed, what was counted is what the
//! files hold, as counting them again from scratch finds.
#![no_main]

use std::sync::Arc;

use libfuzzer_sys::arbitrary::{Result, Unstructured};
use libfuzzer_sys::fuzz_target;
use noxerve_runtime::spaces::memory::Memory;
use noxerve_runtime::spaces::{Handle, Mode, Open, SetTime, Spaces};

/// The names paths are made of: ordinary ones, the special ones, empty
/// ones and absolute starts.
const NAMES: &[&str] = &["a", "b", "l", "..", ".", "", "a/..", "/", "/a", "d/e"];

fn path(u: &mut Unstructured<'_>) -> Result<String> {
    let mut path = String::new();
    for i in 0..u.int_in_range(1..=4)? {
        if i > 0 {
            path.push('/');
        }
        path.push_str(u.choose(NAMES)?);
    }
    if u.ratio(1, 8)? {
        path.push('/');
    }
    Ok(path)
}

fn open(u: &mut Unstructured<'_>) -> Result<Open> {
    Ok(Open {
        read: u.arbitrary()?,
        write: u.arbitrary()?,
        create: u.arbitrary()?,
        exclusive: u.arbitrary()?,
        truncate: u.arbitrary()?,
        directory: u.arbitrary()?,
    })
}

fn time(u: &mut Unstructured<'_>) -> Result<SetTime> {
    let since = std::time::Duration::from_secs(u.arbitrary()?);
    Ok(match u.int_in_range(0..=2)? {
        0 => SetTime::Keep,
        1 => SetTime::Now,
        // A time past what the system can hold is the guest's error, which
        // the WASI implementation refuses before it gets here.
        _ => match std::time::UNIX_EPOCH.checked_add(since) {
            Some(at) => SetTime::At(at),
            None => SetTime::Keep,
        },
    })
}

/// One operation on `spaces`, its handles chosen from `handles`.
fn step(u: &mut Unstructured<'_>, spaces: &Spaces, handles: &mut Vec<Handle>) -> Result<()> {
    let h = handles[u.choose_index(handles.len())?];
    let offset = u.int_in_range(0..=70_000u64)?;
    let len = u.int_in_range(0..=4096usize)?;
    match u.int_in_range(0..=14)? {
        0 => {
            let (p, follow, how) = (path(u)?, u.arbitrary()?, open(u)?);
            if let Ok(new) = spaces.open_at(h, &p, follow, how) {
                handles.push(new);
            }
        }
        1 => {
            let _ = spaces.write(h, offset, &vec![1; len]);
        }
        2 => {
            let _ = spaces.append(h, &vec![2; len]);
        }
        3 => {
            let _ = spaces.set_size(h, offset);
        }
        4 => {
            let _ = spaces.read(h, offset, len as u64);
        }
        5 => {
            let _ = spaces.create_dir_at(h, &path(u)?);
        }
        6 => {
            let _ = spaces.unlink_at(h, &path(u)?);
        }
        7 => {
            let _ = spaces.remove_dir_at(h, &path(u)?);
        }
        8 => {
            let other = handles[u.choose_index(handles.len())?];
            let _ = spaces.rename_at(h, &path(u)?, other, &path(u)?);
        }
        9 => {
            let _ = spaces.symlink_at(h, &path(u)?, &path(u)?);
        }
        10 => {
            let p = path(u)?;
            let _ = spaces.readlink_at(h, &p);
            let _ = spaces.stat_at(h, &p, u.arbitrary()?);
        }
        11 => {
            // The roots stay open; any other handle may close.
            if handles.len() > 2 {
                let i = 2 + u.choose_index(handles.len() - 2)?;
                spaces.close(handles.swap_remove(i));
            }
        }
        12 => {
            let _ = spaces.read_dir(h);
        }
        13 => {
            let _ = spaces.set_times(h, time(u)?, time(u)?);
        }
        _ => {
            let _ = spaces.stat(h);
            let _ = spaces.access(h);
            let _ = spaces.sync(h, u.arbitrary()?);
            let _ = spaces.link_at(h, h);
        }
    }
    Ok(())
}

fuzz_target!(|data: &[u8]| {
    let mut u = Unstructured::new(data);
    let (Ok(a), Ok(b)) = (u.int_in_range(0..=64u64), u.int_in_range(0..=64u64)) else {
        return;
    };
    let modes = [Mode::Sized(a * 1024), Mode::Sized(b * 1024)];
    let memory = Arc::new(Memory::new(2));
    let spaces = Spaces::new(Box::new(memory.clone()), &modes).unwrap();
    let mut handles = vec![spaces.root(0).unwrap(), spaces.root(1).unwrap()];
    while !u.is_empty() {
        if step(&mut u, &spaces, &mut handles).is_err() {
            break;
        }
        for (space, mode) in modes.iter().enumerate() {
            let Mode::Sized(size) = mode else { continue };
            assert!(
                spaces.used(space) <= *size,
                "space {space} is past its size"
            );
        }
    }
    for h in handles {
        spaces.close(h);
    }
    let again = Spaces::new(Box::new(memory), &modes).unwrap();
    for space in 0..modes.len() {
        assert_eq!(again.used(space), spaces.used(space), "space {space}");
    }
});
