//! One suite of tests, run against every backend: what a worker sees of
//! its spaces must not depend on where the files are kept.

use std::path::PathBuf;
use std::sync::Arc;

use super::local::Local;
use super::memory::Memory;
use super::{Backend, ENTRY, Error, Handle, Kind, Mode, Open, Spaces};

const K: u64 = 1024;

/// Where a test's spaces are kept. Three spaces, the same files every time
/// they are opened.
trait Fixture {
    /// Opens the spaces, one per mode, as a host does when a worker starts.
    fn open(&self, modes: &[Mode]) -> Spaces;
    /// Puts a file in a space before it is opened, as the package or the
    /// node would; nothing counts or checks it.
    fn seed(&self, space: usize, name: &str, data: &[u8]);
    /// Places a symbolic link a worker could not make: with an absolute
    /// target, or one that leads out of the space. False where the node
    /// does not allow it to this account (Windows without the privilege).
    fn plant_link(&self, space: usize, target: &str, name: &str) -> bool;
    /// The absolute path of a file outside every space, which a link may
    /// name.
    fn outside(&self) -> String;
    /// Whether that file is still as it was.
    fn outside_untouched(&self) -> bool;
}

struct LocalFixture {
    dir: tempfile::TempDir,
}

impl LocalFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for space in ["s0", "s1", "s2"] {
            std::fs::create_dir(dir.path().join(space)).unwrap();
        }
        std::fs::create_dir(dir.path().join("outside")).unwrap();
        std::fs::write(dir.path().join("outside/secret"), b"secret").unwrap();
        Self { dir }
    }

    fn roots(&self) -> Vec<PathBuf> {
        ["s0", "s1", "s2"]
            .iter()
            .map(|s| self.dir.path().join(s))
            .collect()
    }
}

impl Fixture for LocalFixture {
    fn open(&self, modes: &[Mode]) -> Spaces {
        let local = Local::new(&self.roots()[..modes.len()]).unwrap();
        Spaces::new(Box::new(local), modes).unwrap()
    }

    fn seed(&self, space: usize, name: &str, data: &[u8]) {
        std::fs::write(self.roots()[space].join(name), data).unwrap();
    }

    fn plant_link(&self, space: usize, target: &str, name: &str) -> bool {
        let link = self.roots()[space].join(name);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).unwrap();
            true
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(target, link).is_ok()
        }
    }

    fn outside(&self) -> String {
        let path = self.dir.path().join("outside").join("secret");
        path.to_str().unwrap().to_owned()
    }

    fn outside_untouched(&self) -> bool {
        let outside = self.dir.path().join("outside");
        let names: Vec<_> = std::fs::read_dir(&outside)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names == ["secret"] && std::fs::read(outside.join("secret")).unwrap() == b"secret"
    }
}

struct MemoryFixture {
    memory: Arc<Memory>,
}

impl MemoryFixture {
    fn new() -> Self {
        Self {
            memory: Arc::new(Memory::new(3)),
        }
    }
}

impl Fixture for MemoryFixture {
    fn open(&self, modes: &[Mode]) -> Spaces {
        Spaces::new(Box::new(self.memory.clone()), modes).unwrap()
    }

    fn seed(&self, space: usize, name: &str, data: &[u8]) {
        let m = &self.memory;
        let root = m.root(space).unwrap();
        let open = Open {
            write: true,
            create: true,
            ..Open::default()
        };
        let file = m.open_at(root, name, false, open).unwrap();
        m.write(file, 0, data).unwrap();
        m.close(file);
        m.close(root);
    }

    fn plant_link(&self, space: usize, target: &str, name: &str) -> bool {
        let root = self.memory.root(space).unwrap();
        self.memory.symlink_at(root, target, name).unwrap();
        self.memory.close(root);
        true
    }

    fn outside(&self) -> String {
        // Memory spaces have no outside: any absolute path is one.
        "/outside/secret".into()
    }

    fn outside_untouched(&self) -> bool {
        true
    }
}

fn rw() -> Open {
    Open {
        read: true,
        write: true,
        ..Open::default()
    }
}

fn create() -> Open {
    Open {
        create: true,
        ..rw()
    }
}

fn dir() -> Open {
    Open {
        read: true,
        directory: true,
        ..Open::default()
    }
}

/// Creates `name` in `dir` and writes `len` bytes to it.
fn file_of(s: &Spaces, dir: Handle, name: &str, len: u64) -> Handle {
    let f = s.open_at(dir, name, false, create()).unwrap();
    if len > 0 {
        s.write(f, 0, &vec![7; len as usize]).unwrap();
    }
    f
}

fn sized(bytes: u64) -> Mode {
    Mode::Sized(bytes)
}

// The tests: each runs against every backend (see `suite!` below).

fn writes_stop_at_the_size(f: &dyn Fixture) {
    let s = f.open(&[sized(64 * K)]);
    let root = s.root(0).unwrap();
    assert_eq!(s.used(0), 0);
    let file = file_of(&s, root, "a", 0);
    assert_eq!(s.used(0), ENTRY, "a name costs an entry");
    s.write(file, 0, &vec![1; 40 * K as usize]).unwrap();
    assert_eq!(s.used(0), ENTRY + 40 * K);
    // 4 KiB + 40 KiB + 24 KiB would pass 64 KiB.
    let e = s.write(file, 40 * K, &vec![1; 24 * K as usize]);
    assert_eq!(e, Err(Error::InsufficientSpace));
    assert_eq!(s.used(0), ENTRY + 40 * K, "a refused write counts nothing");
    assert_eq!(s.stat(file).unwrap().size, 40 * K, "and writes nothing");
    // Overwriting what is there costs nothing.
    s.write(file, 0, &vec![2; 40 * K as usize]).unwrap();
    assert_eq!(s.used(0), ENTRY + 40 * K);
    // Exactly the size fits.
    s.write(file, 40 * K, &vec![1; 20 * K as usize]).unwrap();
    assert_eq!(s.used(0), 64 * K);
    assert_eq!(s.write(file, 60 * K, &[1]), Err(Error::InsufficientSpace));
    s.close(file);
    s.close(root);
}

fn appends_stop_at_the_size(f: &dyn Fixture) {
    let s = f.open(&[sized(36 * K)]);
    let root = s.root(0).unwrap();
    let file = file_of(&s, root, "log", 0);
    for _ in 0..7 {
        s.append(file, &[0; 4096]).unwrap();
    }
    assert_eq!(s.used(0), ENTRY + 28 * K);
    assert_eq!(s.append(file, &[0; 4097]), Err(Error::InsufficientSpace));
    s.append(file, &[0; 4096]).unwrap();
    assert_eq!(s.append(file, &[0]), Err(Error::InsufficientSpace));
    assert_eq!(s.stat(file).unwrap().size, 32 * K);
    s.close(file);
    s.close(root);
}

fn set_size_counts_like_a_write(f: &dyn Fixture) {
    let s = f.open(&[sized(16 * K)]);
    let root = s.root(0).unwrap();
    let file = file_of(&s, root, "a", 0);
    assert_eq!(s.set_size(file, 12 * K + 1), Err(Error::InsufficientSpace));
    assert_eq!(s.stat(file).unwrap().size, 0);
    s.set_size(file, 12 * K).unwrap();
    assert_eq!(s.used(0), 16 * K);
    s.set_size(file, 2 * K).unwrap();
    assert_eq!(s.used(0), ENTRY + 2 * K, "shrinking frees");
    s.close(file);
    s.close(root);
}

fn holes_count_as_written(f: &dyn Fixture) {
    let s = f.open(&[sized(64 * K)]);
    let root = s.root(0).unwrap();
    let file = file_of(&s, root, "sparse", 0);
    // One byte at 60 KiB makes a 60 KiB + 1 file: past the size.
    assert_eq!(s.write(file, 60 * K, &[1]), Err(Error::InsufficientSpace));
    s.write(file, 50 * K, &[1]).unwrap();
    assert_eq!(s.used(0), ENTRY + 50 * K + 1);
    // Filling the hole costs nothing more.
    s.write(file, 0, &vec![3; 50 * K as usize]).unwrap();
    assert_eq!(s.used(0), ENTRY + 50 * K + 1);
    s.close(file);
    s.close(root);
}

fn every_entry_costs(f: &dyn Fixture) {
    let s = f.open(&[sized(10 * ENTRY)]);
    let root = s.root(0).unwrap();
    s.create_dir_at(root, "d").unwrap();
    s.symlink_at(root, "d", "l").unwrap_or_else(|e| {
        // Windows may refuse links to this account.
        if !cfg!(windows) {
            panic!("{e}");
        }
        s.create_dir_at(root, "l").unwrap();
    });
    assert_eq!(s.used(0), 2 * ENTRY);
    let mut made = 0;
    let e = loop {
        match s.open_at(root, &format!("d/{made}"), false, create()) {
            Ok(h) => {
                s.close(h);
                made += 1;
            }
            Err(e) => break e,
        }
    };
    assert_eq!(e, Error::InsufficientSpace);
    assert_eq!(made, 8, "empty files are not free");
    assert_eq!(s.used(0), 10 * ENTRY);
    assert_eq!(s.create_dir_at(root, "e"), Err(Error::InsufficientSpace));
    s.unlink_at(root, "d/0").unwrap();
    assert_eq!(s.used(0), 9 * ENTRY);
    s.create_dir_at(root, "e").unwrap();
    s.remove_dir_at(root, "e").unwrap();
    assert_eq!(s.used(0), 9 * ENTRY);
    s.close(root);
}

fn hard_links_are_refused(f: &dyn Fixture) {
    let s = f.open(&[sized(64 * K)]);
    let root = s.root(0).unwrap();
    let file = file_of(&s, root, "a", 10);
    assert_eq!(s.link_at(root, root), Err(Error::NotPermitted));
    s.close(file);
    s.close(root);
}

fn renames_into_a_space_must_fit(f: &dyn Fixture) {
    let s = f.open(&[sized(256 * K), sized(32 * K)]);
    let (big, small) = (s.root(0).unwrap(), s.root(1).unwrap());
    let large = file_of(&s, big, "large", 30 * K);
    s.close(large);
    // 4 KiB + 30 KiB does not fit into 32 KiB.
    assert_eq!(
        s.rename_at(big, "large", small, "large"),
        Err(Error::InsufficientSpace)
    );
    assert_eq!(s.used(0), ENTRY + 30 * K);
    assert_eq!(s.used(1), 0);
    assert_eq!(s.stat_at(big, "large", false).unwrap().size, 30 * K);

    // A tree moves with everything in it.
    s.create_dir_at(big, "tree").unwrap();
    s.create_dir_at(big, "tree/sub").unwrap();
    let mut leaf = Some(file_of(&s, big, "tree/sub/leaf", 8 * K));
    let before = s.used(0);
    let tree = 3 * ENTRY + 8 * K;
    let renamed = s.rename_at(big, "tree", small, "moved");
    if cfg!(windows) && renamed == Err(Error::Access) {
        // Windows refuses to rename a directory with a file open in it,
        // and nothing changed.
        assert_eq!((s.used(0), s.used(1)), (before, 0));
        s.close(leaf.take().unwrap());
        s.rename_at(big, "tree", small, "moved").unwrap();
    } else {
        renamed.unwrap();
    }
    assert_eq!(s.used(0), before - tree);
    assert_eq!(s.used(1), tree);
    if let Some(leaf) = leaf {
        // A file still open moved too: what it writes now counts in its
        // new space.
        assert_eq!(s.space_of(leaf).unwrap(), 1);
        s.write(leaf, 8 * K, &vec![0; 4 * K as usize]).unwrap();
        assert_eq!(s.used(1), tree + 4 * K);
        assert_eq!(s.used(0), before - tree);
        let room = 32 * K - s.used(1);
        assert_eq!(
            s.write(leaf, 12 * K, &vec![0; room as usize + 1]),
            Err(Error::InsufficientSpace)
        );
        s.close(leaf);
    } else {
        let leaf = s.open_at(small, "moved/sub/leaf", false, rw()).unwrap();
        s.write(leaf, 8 * K, &vec![0; 4 * K as usize]).unwrap();
        s.close(leaf);
    }

    // Replacing a file frees it in the space it was in.
    let small_file = file_of(&s, big, "small", K);
    s.close(small_file);
    let used = s.used(1);
    s.rename_at(big, "small", small, "moved/sub/leaf").unwrap();
    assert_eq!(s.used(1), used - 12 * K + K);
    // Within a space a rename never grows it.
    let used = s.used(1);
    s.rename_at(small, "moved/sub/leaf", small, "leaf").unwrap();
    assert_eq!(s.used(1), used);
    s.close(big);
    s.close(small);
}

fn usage_survives_a_restart(f: &dyn Fixture) {
    {
        let s = f.open(&[sized(64 * K), sized(64 * K)]);
        let root = s.root(0).unwrap();
        s.create_dir_at(root, "d").unwrap();
        let file = file_of(&s, root, "d/a", 20 * K);
        s.close(file);
        let file = file_of(&s, root, "b", 10 * K);
        s.close(file);
        assert_eq!(s.used(0), 3 * ENTRY + 30 * K);
        s.close(root);
    }
    // The worker starts again: usage is counted from the files.
    let s = f.open(&[sized(64 * K), sized(64 * K)]);
    assert_eq!(s.used(0), 3 * ENTRY + 30 * K);
    assert_eq!(s.used(1), 0);
    let root = s.root(0).unwrap();
    let file = s.open_at(root, "b", false, rw()).unwrap();
    let room = 64 * K - s.used(0);
    assert_eq!(
        s.append(file, &vec![0; room as usize + 1]),
        Err(Error::InsufficientSpace)
    );
    s.append(file, &vec![0; room as usize]).unwrap();
    s.close(file);
    s.close(root);
    // A manifest that shrank the space: it is past its size, may not grow,
    // and may shrink.
    let s = f.open(&[sized(16 * K)]);
    assert_eq!(s.used(0), 64 * K);
    let root = s.root(0).unwrap();
    assert_eq!(s.create_dir_at(root, "x"), Err(Error::InsufficientSpace));
    s.unlink_at(root, "b").unwrap();
    assert_eq!(s.used(0), 64 * K - ENTRY - (10 * K + room));
    s.close(root);
}

fn a_removed_open_file_counts_until_closed(f: &dyn Fixture) {
    let s = f.open(&[sized(64 * K)]);
    let root = s.root(0).unwrap();
    let file = file_of(&s, root, "tmp", 10 * K);
    s.unlink_at(root, "tmp").unwrap();
    assert_eq!(s.used(0), ENTRY + 10 * K, "its bytes are still on the node");
    s.write(file, 10 * K, &vec![0; 10 * K as usize]).unwrap();
    assert_eq!(s.used(0), ENTRY + 20 * K);
    s.close(file);
    assert_eq!(s.used(0), 0);
    // The same when a rename replaces it.
    let open = file_of(&s, root, "old", 8 * K);
    let new = file_of(&s, root, "new", K);
    s.close(new);
    s.rename_at(root, "new", root, "old").unwrap();
    assert_eq!(s.used(0), 2 * ENTRY + 9 * K);
    s.close(open);
    assert_eq!(s.used(0), ENTRY + K);
    s.close(root);
}

fn truncating_frees(f: &dyn Fixture) {
    let s = f.open(&[sized(64 * K)]);
    let root = s.root(0).unwrap();
    let file = file_of(&s, root, "a", 30 * K);
    s.close(file);
    let open = Open {
        truncate: true,
        ..rw()
    };
    let file = s.open_at(root, "a", false, open).unwrap();
    assert_eq!(s.used(0), ENTRY);
    assert_eq!(s.stat(file).unwrap().size, 0);
    s.close(file);
    s.close(root);
}

fn nothing_leads_out_of_a_space(f: &dyn Fixture) {
    let s_outside = f.outside();
    let s = f.open(&[sized(64 * K), sized(64 * K)]);
    let root = s.root(0).unwrap();
    s.create_dir_at(root, "sub").unwrap();
    let escapes = [
        "../outside/secret",
        "sub/../../outside/secret",
        "sub/../..",
        "..",
        "/etc/passwd",
        "./../s1",
    ];
    for path in escapes {
        assert_eq!(
            s.open_at(root, path, true, Open::default()).err(),
            Some(Error::NotPermitted),
            "{path}"
        );
        assert_eq!(s.stat_at(root, path, true).err(), Some(Error::NotPermitted));
        assert_eq!(
            s.open_at(root, path, true, create()).err(),
            Some(Error::NotPermitted)
        );
    }
    // A directory is a sandbox of its own: `..` stops at it.
    let sub = s.open_at(root, "sub", false, dir()).unwrap();
    assert_eq!(s.stat_at(sub, "..", false), Err(Error::NotPermitted));
    let inside = file_of(&s, root, "inside", 1);
    s.close(inside);
    assert_eq!(s.stat_at(sub, "../inside", false), Err(Error::NotPermitted));
    // A worker cannot make a link with an absolute target.
    assert_eq!(
        s.symlink_at(root, &s_outside, "abs"),
        Err(Error::NotPermitted)
    );
    // It can make a relative one that leads out, but not follow it.
    if s.symlink_at(root, "../outside/secret", "up").is_ok() {
        assert_eq!(s.stat_at(root, "up", true), Err(Error::NotPermitted));
        assert_eq!(
            s.open_at(root, "up", true, create()).err(),
            Some(Error::NotPermitted)
        );
        assert_eq!(s.stat_at(root, "up", false).unwrap().kind, Kind::Symlink);
    }
    // Links placed by someone else, absolute or relative, are not followed
    // out either.
    let planted = f.plant_link(0, &s_outside, "planted-abs")
        & f.plant_link(0, "../outside/secret", "planted-rel")
        & f.plant_link(0, "sub/../../outside/secret", "planted-deep");
    if planted {
        for name in ["planted-abs", "planted-rel", "planted-deep"] {
            assert_eq!(
                s.open_at(root, name, true, Open::default()).err(),
                Some(Error::NotPermitted),
                "{name}"
            );
            // On Windows a link to a file is no directory to pass through.
            let through = format!("{name}/x");
            let err = s.open_at(root, &through, true, create()).err();
            let windows = cfg!(windows) && err == Some(Error::NotDirectory);
            assert!(
                windows || err == Some(Error::NotPermitted),
                "{through}: {err:?}"
            );
            assert_eq!(
                s.open_at(root, name, true, create()).err(),
                Some(Error::NotPermitted),
                "{name}"
            );
        }
        assert_eq!(s.readlink_at(root, "planted-abs"), Err(Error::NotPermitted));
        assert_eq!(
            s.readlink_at(root, "planted-rel").unwrap(),
            "../outside/secret"
        );
    }
    assert!(f.outside_untouched());
    s.close(sub);
    s.close(root);
}

fn links_inside_a_space_work(f: &dyn Fixture) {
    if cfg!(windows) {
        // Links need a privilege there that tests do not have.
        return;
    }
    let s = f.open(&[sized(64 * K)]);
    let root = s.root(0).unwrap();
    s.create_dir_at(root, "a").unwrap();
    s.create_dir_at(root, "a/b").unwrap();
    let file = file_of(&s, root, "a/b/f", 3);
    s.close(file);
    s.symlink_at(root, "a/b", "to-b").unwrap();
    s.symlink_at(root, "../f", "a/b/up").unwrap();
    assert_eq!(s.stat_at(root, "to-b/f", false).unwrap().size, 3);
    // `..` after a link is taken from where the link led.
    assert_eq!(s.stat_at(root, "to-b/../b/f", false).unwrap().size, 3);
    assert_eq!(s.readlink_at(root, "to-b").unwrap(), "a/b");
    // A loop is found.
    s.symlink_at(root, "loop2", "loop1").unwrap();
    s.symlink_at(root, "loop1", "loop2").unwrap();
    assert_eq!(s.stat_at(root, "loop1", true), Err(Error::Loop));
    // Opening a link without following it fails.
    assert_eq!(
        s.open_at(root, "to-b", false, Open::default()).err(),
        Some(Error::Loop)
    );
    s.close(root);
}

fn read_only_spaces_refuse_every_change(f: &dyn Fixture) {
    f.seed(2, "asset", b"static");
    let s = f.open(&[sized(64 * K), sized(64 * K), Mode::ReadOnly]);
    let root = s.root(2).unwrap();
    let file = s.open_at(root, "asset", false, Open::default()).unwrap();
    assert_eq!(s.read(file, 0, 100).unwrap(), b"static");
    assert!(!s.access(file).unwrap().write);
    assert!(!s.access(root).unwrap().mutate);
    assert_eq!(s.write(file, 0, b"x"), Err(Error::BadDescriptor));
    for open in [
        rw(),
        create(),
        Open {
            truncate: true,
            ..Open::default()
        },
    ] {
        assert_eq!(
            s.open_at(root, "asset", false, open).err(),
            Some(Error::ReadOnly)
        );
    }
    assert_eq!(
        s.open_at(root, "new", false, create()).err(),
        Some(Error::ReadOnly)
    );
    assert_eq!(s.create_dir_at(root, "d"), Err(Error::ReadOnly));
    assert_eq!(s.symlink_at(root, "asset", "l"), Err(Error::ReadOnly));
    assert_eq!(s.unlink_at(root, "asset"), Err(Error::ReadOnly));
    assert_eq!(s.remove_dir_at(root, "asset"), Err(Error::ReadOnly));
    assert_eq!(s.link_at(root, root), Err(Error::ReadOnly));
    let data = s.root(0).unwrap();
    assert_eq!(
        s.rename_at(root, "asset", data, "asset"),
        Err(Error::ReadOnly)
    );
    let mine = file_of(&s, data, "mine", 1);
    s.close(mine);
    assert_eq!(
        s.rename_at(data, "mine", root, "mine"),
        Err(Error::ReadOnly)
    );
    assert_eq!(
        s.set_times(file, super::SetTime::Keep, super::SetTime::Keep),
        Err(Error::ReadOnly)
    );
    assert_eq!(s.read(file, 0, 100).unwrap(), b"static");
    assert_eq!(s.used(2), 0);
    s.close(file);
    s.close(data);
    s.close(root);
}

fn the_same_answers_everywhere(f: &dyn Fixture) {
    let s = f.open(&[sized(256 * K)]);
    let root = s.root(0).unwrap();
    s.create_dir_at(root, "d").unwrap();
    let file = file_of(&s, root, "d/f", 5);
    s.close(file);
    let file = file_of(&s, root, "g", 0);
    s.close(file);
    assert_eq!(s.create_dir_at(root, "d"), Err(Error::Exist));
    assert_eq!(
        s.open_at(root, "missing", false, rw()).err(),
        Some(Error::NoEntry)
    );
    assert_eq!(
        s.open_at(
            root,
            "g",
            false,
            Open {
                exclusive: true,
                ..create()
            }
        )
        .err(),
        Some(Error::Exist)
    );
    assert_eq!(
        s.open_at(root, "g", false, dir()).err(),
        Some(Error::NotDirectory)
    );
    assert_eq!(
        s.open_at(root, "g/x", false, Open::default()).err(),
        Some(Error::NotDirectory)
    );
    assert_eq!(
        s.open_at(root, "d", false, rw()).err(),
        Some(Error::IsDirectory)
    );
    assert_eq!(
        s.open_at(
            root,
            "d",
            false,
            Open {
                directory: true,
                create: true,
                ..Open::default()
            }
        )
        .err(),
        Some(Error::Invalid)
    );
    assert_eq!(s.remove_dir_at(root, "d"), Err(Error::NotEmpty));
    assert_eq!(s.remove_dir_at(root, "g"), Err(Error::NotDirectory));
    assert_eq!(s.unlink_at(root, "d"), Err(Error::IsDirectory));
    assert_eq!(s.unlink_at(root, "nothing"), Err(Error::NoEntry));
    assert_eq!(s.rename_at(root, "nothing", root, "x"), Err(Error::NoEntry));
    s.create_dir_at(root, "e").unwrap();
    assert_eq!(s.rename_at(root, "e", root, "d"), Err(Error::NotEmpty));
    assert_eq!(s.rename_at(root, "g", root, "e"), Err(Error::IsDirectory));
    assert_eq!(s.rename_at(root, "e", root, "g"), Err(Error::NotDirectory));
    if !cfg!(windows) {
        assert_eq!(s.rename_at(root, "d", root, "d/inner"), Err(Error::Invalid));
    }
    s.rename_at(root, "e", root, "d2").unwrap();
    // Listings: names in order, `.` and `..` left out.
    let d = s.open_at(root, ".", false, dir()).unwrap();
    let names: Vec<_> = s
        .read_dir(d)
        .unwrap()
        .into_iter()
        .map(|e| (e.name, e.kind))
        .collect();
    assert_eq!(
        names,
        [
            ("d".to_owned(), Kind::Directory),
            ("d2".to_owned(), Kind::Directory),
            ("g".to_owned(), Kind::File),
        ]
    );
    // Reading past the end gives nothing; reading needs a readable handle.
    let file = s.open_at(root, "d/f", false, rw()).unwrap();
    assert_eq!(s.read(file, 0, 100).unwrap(), [7; 5]);
    assert_eq!(s.read(file, 5, 100).unwrap(), b"");
    let write_only = s
        .open_at(
            root,
            "d/f",
            false,
            Open {
                write: true,
                ..Open::default()
            },
        )
        .unwrap();
    assert_eq!(s.read(write_only, 0, 1), Err(Error::BadDescriptor));
    assert_eq!(s.read(d, 0, 1), Err(Error::BadDescriptor));
    s.close(write_only);
    s.close(file);
    s.close(d);
    s.close(root);
}

macro_rules! suite {
    ($($test:ident),* $(,)?) => {
        mod local_backend {
            $(#[test] fn $test() { super::$test(&super::LocalFixture::new()) })*
        }
        mod memory_backend {
            $(#[test] fn $test() { super::$test(&super::MemoryFixture::new()) })*
        }
    };
}

suite!(
    writes_stop_at_the_size,
    appends_stop_at_the_size,
    set_size_counts_like_a_write,
    holes_count_as_written,
    every_entry_costs,
    hard_links_are_refused,
    renames_into_a_space_must_fit,
    usage_survives_a_restart,
    a_removed_open_file_counts_until_closed,
    truncating_frees,
    nothing_leads_out_of_a_space,
    links_inside_a_space_work,
    read_only_spaces_refuse_every_change,
    the_same_answers_everywhere,
);
